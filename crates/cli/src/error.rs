//! Failures and exit statuses (docs/cli.md, section 5).

use std::process::ExitCode;

use refmd_engine::session::{AuthError, SessionError};

/// The kind of a failure, which determines the exit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Any other failure: exit status 1.
    Failure,
    /// Invalid arguments: exit status 2.
    Usage,
    /// Not signed in, or the sign-in expired: exit status 3.
    SignedOut,
    /// A path or workspace does not exist or is ambiguous: exit status 4.
    NotFound,
    /// The server could not be reached in time: exit status 5.
    Offline,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Failure => "failure",
            Self::Usage => "usage",
            Self::SignedOut => "signed_out",
            Self::NotFound => "not_found",
            Self::Offline => "offline",
        }
    }

    pub fn exit_code(self) -> ExitCode {
        ExitCode::from(match self {
            Self::Failure => 1,
            Self::Usage => 2,
            Self::SignedOut => 3,
            Self::NotFound => 4,
            Self::Offline => 5,
        })
    }
}

/// A failure of a command.
#[derive(Debug)]
pub struct CliError {
    pub kind: ErrorKind,
    pub message: String,
}

impl CliError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Failure, message)
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Usage, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    pub fn signed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::SignedOut, message)
    }
}

impl core::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<refmd_engine::Error> for CliError {
    fn from(error: refmd_engine::Error) -> Self {
        match error {
            refmd_engine::Error::NoAccount => {
                Self::signed_out("no account exists on this device; run `refmd account create`")
            }
            refmd_engine::Error::NoWorkspace => Self::not_found(error.to_string()),
            refmd_engine::Error::Refused("permission") => {
                Self::failure("this account's role in the workspace does not permit this change")
            }
            other => Self::failure(other.to_string()),
        }
    }
}

impl From<SessionError> for CliError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Auth(AuthError::SignedOut) => {
                Self::signed_out("the sign-in has expired; run `refmd login`")
            }
            SessionError::Auth(AuthError::Http(error)) => {
                Self::new(ErrorKind::Offline, error.to_string())
            }
            SessionError::Engine(error) => error.into(),
            SessionError::Connection(message) => Self::new(ErrorKind::Offline, message),
            SessionError::OtherDevice(_) => Self::failure(
                "this user already has an account; run `refmd login` to add this device to it",
            ),
            other => Self::failure(other.to_string()),
        }
    }
}

impl From<AuthError> for CliError {
    fn from(error: AuthError) -> Self {
        SessionError::Auth(error).into()
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::failure(error.to_string())
    }
}
