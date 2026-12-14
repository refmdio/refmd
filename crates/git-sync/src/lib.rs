//! Pure-Rust built-in Git synchronization engine for RefMD workspaces
//! (smart HTTP/HTTPS + SSHv2 wire protocol, packfile codec, three-way merge).
//!
//! Transport (Desktop direct TLS/TCP vs Web zero-knowledge relay worker) and
//! encrypted workspace document storage are supplied through [`host::Host`].

pub mod config;
pub mod error;
pub mod host;
pub mod merge;
pub mod object;
pub mod pack;
pub mod paths;
pub mod pkt;
pub mod protocol;
pub mod sync;
pub mod tree;

pub use config::{
    Config, Data, FileState, HistoryEntry, RemoteTarget, Settings, SshTarget, State,
    credential_name, parse_remote_target, ssh_pubkey_credential_name,
};
pub use error::GitError;
pub use host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse, SshKeygenResult,
};
pub use sync::{
    ConflictDoc, Outcome, PendingChange, SyncMode, SyncOptions, WorkspaceInspection,
    inspect_workspace, resolve_document_conflict, synchronize, synchronize_with,
};
