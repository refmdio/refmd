//! Failures of synchronization.

use std::fmt;

/// A failure of the Git protocol or of synchronization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// The server's response does not follow the protocol.
    Protocol(String),
    /// An object or packfile is malformed.
    Corrupt(String),
    /// The server reported an error.
    Remote(String),
    /// The server answered with an HTTP status other than success.
    Http(u16),
    /// The server requires credentials, or rejected the ones given.
    Unauthorized,
    /// The repository uses something this plugin does not support, such as
    /// SHA-256 object identifiers.
    Unsupported(String),
    /// The server did not accept a push.
    Rejected(String),
    /// A host function failed.
    Host(String),
    /// The plugin is not configured for the workspace.
    NotConfigured,
}

impl GitError {
    pub fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol(message.into())
    }

    pub fn corrupt(message: impl Into<String>) -> Self {
        Self::Corrupt(message.into())
    }

    pub fn remote(message: String) -> Self {
        Self::Remote(message)
    }
}

impl fmt::Display for GitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(message) => write!(
                formatter,
                "unexpected response from the Git server: {message}"
            ),
            Self::Corrupt(message) => write!(formatter, "malformed Git data: {message}"),
            Self::Remote(message) => write!(formatter, "the Git server reported: {message}"),
            Self::Http(status) => write!(
                formatter,
                "the Git server answered with HTTP status {status}"
            ),
            Self::Unauthorized => formatter.write_str("the Git server requires valid credentials"),
            Self::Unsupported(message) => write!(formatter, "unsupported repository: {message}"),
            Self::Rejected(message) => {
                write!(formatter, "the Git server rejected the push: {message}")
            }
            Self::Host(message) => write!(formatter, "{message}"),
            Self::NotConfigured => {
                formatter.write_str("Git synchronization is not configured for this workspace")
            }
        }
    }
}

impl std::error::Error for GitError {}

impl From<refmd_plugin_sdk::Error> for GitError {
    fn from(error: refmd_plugin_sdk::Error) -> Self {
        Self::Host(format!("{}: {}", error.code, error.message))
    }
}
