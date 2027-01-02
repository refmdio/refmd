//! Command-line argument definitions (`clap`) for `refmd`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::{plugin, settings, share, skill};

#[derive(Parser)]
#[command(
    name = "refmd",
    version,
    about = "The RefMD command-line client",
    after_help = "AI agents: run `refmd skill install` (or `refmd skill print`) to install or read the RefMD agent skill."
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: Global,

    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Args)]
pub(crate) struct Global {
    /// The server, such as `https://refmd.example`. Defaults to the most
    /// recently used one.
    #[arg(long, global = true, env = "REFMD_SERVER")]
    pub(crate) server: Option<String>,

    /// Account identifier (`@<id>` or `<id>`) to select when multiple profiles exist.
    #[arg(long, global = true, env = "REFMD_ACCOUNT")]
    pub(crate) account: Option<String>,

    /// The directory of this client's databases and settings.
    #[arg(long, global = true, env = "REFMD_DATA_DIR")]
    pub(crate) data_dir: Option<PathBuf>,

    /// Prints results and errors as JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// How long to wait for the server, in seconds.
    #[arg(long, global = true, default_value_t = 60)]
    pub(crate) timeout: u64,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Signs in to the server through the browser, adding this device to the
    /// account if it is not one of its devices yet.
    Login {
        #[command(flatten)]
        browser: Browser,
        /// Adds this device with the account's recovery key, read from
        /// standard input, instead of approving it on another device.
        #[arg(long, conflicts_with = "restricted")]
        recovery_key: bool,
        /// Asks to be added with limited access to some workspaces, as for an
        /// automation client or an AI tool's MCP server. The other device
        /// chooses the workspaces when it approves.
        #[arg(long)]
        restricted: bool,
    },
    /// Signs out and deletes this device's data.
    Logout {
        /// Deletes changes that have not been sent yet.
        #[arg(long)]
        force: bool,
    },
    /// Shows the accounts on this device and what waits to be sent.
    Status,
    /// Manages the account.
    #[command(subcommand)]
    Account(AccountCommand),
    /// Lists or adds the account's devices.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Sends local changes and receives the server's.
    Sync,
    /// Lists or creates workspaces.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// Lists workspaces, or the contents of a workspace or folder.
    Ls {
        path: Option<String>,
        /// Shows kinds and identifiers.
        #[arg(short, long)]
        long: bool,
        /// Lists folders' contents too.
        #[arg(short = 'R', long)]
        recursive: bool,
        #[command(flatten)]
        read: Read_,
    },
    /// Prints a document's text.
    Cat {
        path: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Edits a document in $VISUAL or $EDITOR.
    Edit {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Replaces a document's text with standard input or a file, creating the
    /// document if it does not exist.
    Write {
        path: String,
        /// Reads the text from this file instead of standard input.
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Document type when creating a new document (defaults to `markdown`,
        /// e.g. `org.refmd.bases/base` or `org.refmd.canvas/canvas`).
        #[arg(short = 't', long = "type")]
        doc_type: Option<String>,
        /// Creates missing folders.
        #[arg(short, long)]
        parents: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Creates a folder.
    Mkdir {
        path: String,
        /// Creates missing folders and accepts an existing one.
        #[arg(short, long)]
        parents: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Moves a document or folder into a folder, or to the top of its
    /// workspace.
    Mv {
        path: String,
        /// The folder, or the workspace for its top level.
        destination: Option<String>,
        /// Moves to the top of the workspace.
        #[arg(long, conflicts_with = "destination")]
        root: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Renames a document or folder.
    Rename {
        path: String,
        title: String,
        #[command(flatten)]
        change: Change,
    },
    /// Moves a document or folder, with everything in it, to the trash.
    Rm {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Lists, restores, or permanently deletes what is in the trash.
    #[command(subcommand)]
    Trash(TrashCommand),
    /// Searches titles, text, and tags on this device; #TAG finds a tag.
    Search {
        query: String,
        /// Searches only this workspace.
        #[arg(short, long)]
        workspace: Option<String>,
        #[command(flatten)]
        read: Read_,
    },
    /// Writes documents as Markdown files into a directory.
    Export {
        path: String,
        directory: PathBuf,
        /// Overwrites existing files.
        #[arg(long)]
        force: bool,
        /// Exports a full backup including plugin documents and `refmd-backup.json` metadata (tags, comments, plugin data).
        #[arg(long)]
        backup: bool,
        #[command(flatten)]
        read: Read_,
    },
    /// Imports Markdown files and directories into a workspace or folder.
    Import {
        source: PathBuf,
        path: String,
        /// Replaces documents with the same title.
        #[arg(long)]
        overwrite: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Serves the account's documents to AI tools as a Model Context
    /// Protocol server over standard input and output, or over Streamable HTTP
    /// with `--http`.
    Mcp {
        /// Offers only the tools that read.
        #[arg(long)]
        read_only: bool,
        /// Makes only this workspace visible, by name or `@id`; may be
        /// repeated.
        #[arg(long = "workspace", value_name = "WORKSPACE")]
        workspaces: Vec<String>,
        /// Uses the copy on this device without connecting; changes are sent
        /// by the next command that synchronizes.
        #[arg(long)]
        offline: bool,
        /// Allows changes to documents and folders that share links expose,
        /// such as creating a document in a shared folder.
        #[arg(long)]
        allow_shared: bool,
        /// Runs on a device with full access to the account. Without it,
        /// the server runs only on a device with limited access.
        #[arg(long)]
        full_device: bool,
        /// Display name shown on live presence cursors while this MCP server
        /// reads or edits documents (defaults to the MCP client name or "AI Agent").
        #[arg(long, env = "REFMD_MCP_NAME")]
        name: Option<String>,
        #[command(flatten)]
        http: crate::mcp::http::HttpTransportArgs,
    },
    /// Publishes a document as a public web page, as plaintext.
    Publish {
        path: String,
        /// Withdraws the publication instead.
        #[arg(long)]
        withdraw: bool,
        /// Allows search engines to list the page; otherwise it asks them
        /// not to.
        #[arg(long, conflicts_with = "withdraw")]
        allow_search_engines: bool,
    },
    /// Attaches a local file to a document (encrypted end-to-end) and prints
    /// its relative path (`attachments/...`) for Markdown links or images.
    Attach {
        /// Target document path or `@id`.
        document: String,
        /// Path to the local file to attach.
        file: PathBuf,
        /// Optional attachment filename (defaults to the file's basename).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Lists, downloads, adds, or deletes document attachments.
    #[command(subcommand)]
    Attachments(AttachmentsCommand),
    /// Lists or updates document and workspace tags.
    #[command(subcommand)]
    Tags(TagsCommand),
    /// Lists, posts, or resolves document comment threads.
    #[command(subcommand)]
    Comments(CommentsCommand),
    /// Lists, inspects, or restores past document versions.
    #[command(subcommand)]
    History(HistoryCommand),
    /// Creates, lists, or revokes account-side E2EE share links.
    #[command(subcommand)]
    Links(LinksCommand),
    /// Synchronizes continuously and prints workspace/document changes.
    Watch {
        /// Optional workspace name or `@id` to filter events.
        #[arg(short, long)]
        workspace: Option<String>,
        /// Poll interval in seconds (default 5).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Runs a single sync snapshot and exits (useful for scripts/tests).
        #[arg(long)]
        once: bool,
    },
    /// Works with documents through an E2EE share link as a guest.
    Share(share::ShareArgs),
    /// Reads and updates synchronized UI configuration across devices.
    #[command(subcommand)]
    Config(settings::ConfigCommand),
    /// Installs and switches custom `.refmd-theme` packages across devices.
    #[command(subcommand)]
    Theme(settings::ThemeCommand),
    /// Installs or prints the built-in AI agent skill (`SKILL.md`).
    #[command(subcommand)]
    Skill(skill::SkillCommand),
    /// Scaffolds, packs, and inspects RefMD WebAssembly plugins.
    #[command(subcommand)]
    Plugin(plugin::PluginCommand),
}

#[derive(Args)]
pub(crate) struct Browser {
    /// Prints the sign-in address without opening a browser.
    #[arg(long)]
    pub(crate) no_browser: bool,
}

/// Options of commands that only read.
#[derive(Args)]
pub(crate) struct Read_ {
    /// Synchronizes with the server first.
    #[arg(long)]
    pub(crate) sync: bool,
}

/// Options of commands that change workspaces.
#[derive(Args)]
pub(crate) struct Change {
    /// Keeps the change on this device; it is sent by the next command that
    /// synchronizes.
    #[arg(long)]
    pub(crate) offline: bool,
}

#[derive(Subcommand)]
pub(crate) enum AccountCommand {
    /// Signs in and creates the account, with this client as its first
    /// device.
    Create(Browser),
    /// Shows storage usage and quota limits for this account and its workspaces.
    Usage,
    /// Shows or claims this account's federated handle (`@localpart:server`).
    Handle {
        /// Claim or update your local handle localpart (e.g. `alice`).
        #[arg(long)]
        set: Option<String>,
    },
    /// Lists pending federated workspace invitations addressed to this account.
    Invites,
    /// Accepts a pending federated workspace invitation and joins the workspace.
    AcceptInvite {
        /// Invitation UUID from `refmd account invites`.
        id: String,
    },
    /// Declines a pending federated workspace invitation locally.
    DeclineInvite {
        /// Invitation UUID from `refmd account invites`.
        id: String,
    },
    /// Signs out every device and revokes all active tokens.
    SignOutEverywhere {
        /// Confirms signing out everywhere without prompting.
        #[arg(long)]
        yes: bool,
    },
    /// Permanently deletes this account and its personal workspaces.
    Delete {
        /// Sends a one-time email verification code for account deletion and exits.
        #[arg(long)]
        send_code: bool,
        /// Current account password for re-authentication.
        #[arg(long)]
        password: Option<String>,
        /// 8-digit emailed verification code for re-authentication.
        #[arg(long)]
        code: Option<String>,
        /// Confirms permanent account deletion.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum TrashCommand {
    /// Lists what is in the trash, in every workspace or in one.
    List {
        workspace: Option<String>,
        #[command(flatten)]
        read: Read_,
    },
    /// Restores a document or folder from the trash.
    Restore {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Deletes a document or folder in the trash permanently, for every
    /// member.
    Purge {
        path: String,
        /// Confirms the permanent deletion without asking.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum DeviceCommand {
    /// Lists the account's devices.
    List,
    /// Approves a new device that asked to join the account: both devices
    /// show the same seven emoji, and the device is added once they match.
    Add {
        /// Approves without asking when the new device shows these emoji,
        /// by name and in order, such as "dog cat lion …"; for scripts that
        /// read them from the new device.
        #[arg(long)]
        emoji: Option<String>,
        /// Adds the device with access only to the workspaces given with
        /// --workspace, as for an automation client or an AI tool's MCP
        /// server.
        #[arg(long, requires = "workspaces")]
        restricted: bool,
        /// A workspace the restricted device may use, by name or `@id`; may
        /// be repeated.
        #[arg(long = "workspace", value_name = "WORKSPACE", requires = "restricted")]
        workspaces: Vec<String>,
        /// Lets the restricted device change documents, not only read and
        /// comment.
        #[arg(long, requires = "restricted")]
        edit: bool,
        /// Lets the restricted device move documents and folders to the trash.
        #[arg(long, requires = "restricted")]
        delete: bool,
        /// Limits the restricted device to reading documents only (no
        /// commenting, editing, or deleting).
        #[arg(
            long,
            requires = "restricted",
            conflicts_with_all = ["edit", "delete"]
        )]
        read_only: bool,
    },
    /// Revokes another device of this account (revoking a full device requires
    /// --recovery-key).
    Revoke {
        /// Device identifier (base64url, with or without leading `@`).
        device: String,
        /// Account recovery key (required when revoking a full device).
        #[arg(long)]
        recovery_key: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum WorkspaceCommand {
    /// Lists the workspaces.
    List {
        #[command(flatten)]
        read: Read_,
    },
    /// Creates a workspace.
    Create {
        name: String,
        #[command(flatten)]
        change: Change,
    },
    /// Permanently deletes a workspace (owner on a full device only).
    Delete {
        workspace: String,
        /// Confirms permanent deletion of the workspace.
        #[arg(long)]
        yes: bool,
    },
    /// Leaves a workspace (cannot be used by the sole owner).
    Leave {
        workspace: String,
        /// Confirms leaving the workspace.
        #[arg(long)]
        yes: bool,
    },
    /// Lists the members of a workspace.
    Members {
        workspace: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Promotes another workspace member to co-owner.
    PromoteOwner { workspace: String, account: String },
    /// Atomically transfers ownership to another member and demotes yourself.
    TransferOwner {
        workspace: String,
        account: String,
        /// Role to assign to yourself (defaults to Admin).
        #[arg(long)]
        demote_role: Option<String>,
    },
    /// Invites a user by email address or federated handle (`@localpart:server`).
    Invite {
        workspace: String,
        /// Email address (`alice@example.com`) or federated handle (`@alice:refmd.io`).
        target: String,
        /// Role name to assign (defaults to Editor).
        #[arg(long, default_value = "Editor")]
        role: String,
    },
    /// Removes a member from a workspace.
    RemoveMember { workspace: String, account: String },
    /// Changes a member's role in a workspace.
    SetRole {
        workspace: String,
        account: String,
        role: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum TagsCommand {
    /// Lists all tags in a workspace (or all workspaces) with document counts.
    List {
        workspace: Option<String>,
        #[command(flatten)]
        read: Read_,
    },
    /// Prints the tags of a document.
    Get {
        document: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Sets the explicit tags of a document.
    Set {
        document: String,
        /// Tag names (pass none to clear all explicit tags).
        tags: Vec<String>,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum CommentsCommand {
    /// Lists comment threads on a document.
    List {
        document: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Posts a new comment or replies to an existing thread.
    Post {
        document: String,
        text: String,
        /// Optional thread `@id` to reply to.
        #[arg(long)]
        thread: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Marks a comment thread resolved or reopens it.
    Resolve {
        document: String,
        thread: String,
        /// Reopens the thread instead of resolving it.
        #[arg(long)]
        reopen: bool,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum HistoryCommand {
    /// Lists recorded versions of a document, newest first.
    List {
        document: String,
        #[arg(long, default_value_t = 25)]
        limit: usize,
        #[command(flatten)]
        read: Read_,
    },
    /// Prints a document's text at a past version (`<peer>:<counter>`).
    Show {
        document: String,
        version: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Restores a document to a past version as a new change.
    Restore {
        document: String,
        version: String,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum AttachmentsCommand {
    /// Lists attachments registered on a document.
    List {
        document: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Downloads a cached encrypted attachment to a file or stdout (`-`).
    Get {
        document: String,
        /// Attachment `@id` or relative path (`attachments/...`).
        attachment: String,
        /// Destination file path (`-` writes raw bytes to stdout).
        #[arg(short, long)]
        output: PathBuf,
        #[command(flatten)]
        read: Read_,
    },
    /// Attaches a local file to a document.
    Add {
        document: String,
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Detaches an attachment from a document and cleans up unreferenced local cache chunks.
    Delete {
        document: String,
        /// Attachment `@id` or relative path (`attachments/...`).
        attachment: String,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum LinksCommand {
    /// Lists active share links in a workspace.
    List {
        workspace: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Creates an E2EE share link for a document or folder and prints its URL.
    Create {
        path: String,
        /// Access level: `view`, `comment`, or `edit`.
        #[arg(long, default_value = "view")]
        level: String,
        /// Optional expiry duration in hours from now.
        #[arg(long)]
        expires_hours: Option<u64>,
        /// Optional maximum number of guest devices.
        #[arg(long)]
        guest_limit: Option<u32>,
        #[command(flatten)]
        change: Change,
    },
    /// Revokes an active share link in a workspace.
    Revoke {
        workspace: String,
        /// Link `@id` from `refmd links list`.
        link: String,
        #[command(flatten)]
        change: Change,
    },
}
