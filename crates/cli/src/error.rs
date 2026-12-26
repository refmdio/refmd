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

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(ErrorKind::Failure, "failure", ExitCode::from(1))]
    #[case(ErrorKind::Usage, "usage", ExitCode::from(2))]
    #[case(ErrorKind::SignedOut, "signed_out", ExitCode::from(3))]
    #[case(ErrorKind::NotFound, "not_found", ExitCode::from(4))]
    #[case(ErrorKind::Offline, "offline", ExitCode::from(5))]
    fn error_kind_names_and_exit_codes(
        #[case] kind: ErrorKind,
        #[case] name: &str,
        #[case] code: ExitCode,
    ) {
        assert_eq!(kind.name(), name);
        assert_eq!(kind.exit_code(), code);
    }

    #[test]
    fn constructors_and_display() {
        assert_eq!(CliError::failure("f").to_string(), "f");
        assert_eq!(CliError::usage("u").kind, ErrorKind::Usage);
        assert_eq!(CliError::not_found("n").kind, ErrorKind::NotFound);
        assert_eq!(CliError::signed_out("s").kind, ErrorKind::SignedOut);
    }

    #[test]
    fn converts_engine_session_auth_and_io_errors() {
        let e1 = CliError::from(refmd_engine::Error::NoAccount);
        assert_eq!(e1.kind, ErrorKind::SignedOut);
        assert!(e1.message.contains("account create"));

        let e2 = CliError::from(refmd_engine::Error::NoWorkspace);
        assert_eq!(e2.kind, ErrorKind::NotFound);

        let e3 = CliError::from(refmd_engine::Error::Refused("permission"));
        assert_eq!(e3.kind, ErrorKind::Failure);
        assert!(e3.message.contains("role"));

        let e4 = CliError::from(refmd_engine::Error::Refused("other"));
        assert_eq!(e4.kind, ErrorKind::Failure);

        let s1 = CliError::from(AuthError::SignedOut);
        assert_eq!(s1.kind, ErrorKind::SignedOut);

        let s2 = CliError::from(SessionError::Connection("timeout".into()));
        assert_eq!(s2.kind, ErrorKind::Offline);

        let s3 = CliError::from(SessionError::OtherDevice(refmd_engine::Id([1u8; 16])));
        assert_eq!(s3.kind, ErrorKind::Failure);
        assert!(s3.message.contains("refmd login"));

        let s4 = CliError::from(SessionError::Engine(refmd_engine::Error::NoWorkspace));
        assert_eq!(s4.kind, ErrorKind::NotFound);

        let io_err = CliError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
        assert_eq!(io_err.kind, ErrorKind::Failure);
        assert!(io_err.message.contains("missing"));
    }
}
