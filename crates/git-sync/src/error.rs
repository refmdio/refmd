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
    /// The SSH server presented a host key not yet pinned by the user.
    UntrustedHostKey {
        algorithm: String,
        fingerprint: String,
        well_known_host: Option<String>,
    },
    /// The SSH server's host key did not match the pinned fingerprint.
    HostKeyMismatch {
        expected: String,
        actual: String,
        algorithm: String,
    },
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
            Self::UntrustedHostKey {
                algorithm,
                fingerprint,
                well_known_host,
            } => match well_known_host {
                Some(host) => write!(
                    formatter,
                    "Verify SSH host key ({algorithm}, matches published {host} key): {fingerprint}"
                ),
                None => write!(
                    formatter,
                    "Verify SSH host key ({algorithm}): {fingerprint}"
                ),
            },
            Self::HostKeyMismatch {
                expected, actual, ..
            } => write!(
                formatter,
                "SSH host key changed! Expected {expected}, got {actual}"
            ),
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

impl GitError {
    /// Maps a structured transport error code and message (from
    /// `refmd_git_transport::rpc::transport_error_code_and_message`) into a
    /// typed [`GitError`].
    pub fn from_transport_code(code: &str, message: &str) -> Self {
        match code {
            "auth_failed" => Self::Unauthorized,
            "untrusted_host_key" => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(message)
                    && let (Some(algorithm), Some(fingerprint)) =
                        (val["algorithm"].as_str(), val["fingerprint"].as_str())
                {
                    return Self::UntrustedHostKey {
                        algorithm: algorithm.to_owned(),
                        fingerprint: fingerprint.to_owned(),
                        well_known_host: val["well_known_host"].as_str().map(str::to_owned),
                    };
                }
                Self::Host(format!("{code}: {message}"))
            }
            "host_key_mismatch" => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(message)
                    && let (Some(expected), Some(actual), Some(algorithm)) = (
                        val["expected"].as_str(),
                        val["actual"].as_str(),
                        val["algorithm"].as_str(),
                    )
                {
                    return Self::HostKeyMismatch {
                        expected: expected.to_owned(),
                        actual: actual.to_owned(),
                        algorithm: algorithm.to_owned(),
                    };
                }
                Self::Host(format!("{code}: {message}"))
            }
            _ => Self::Host(format!("{code}: {message}")),
        }
    }
}
