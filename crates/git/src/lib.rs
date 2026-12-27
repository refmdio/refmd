//! Pure-Rust built-in Git synchronization engine and zero-knowledge transport
//! layer for RefMD workspaces (smart HTTP/HTTPS + SSHv2 wire protocol,
//! packfile codec, three-way merge, PQC SSHv2, and Web TLS 1.3 worker).
//!
//! By default (`default = []`), only the pure-Git sync engine is compiled with
//! zero SSH/TLS/crypto dependencies. Enable `ssh`, `tls-http`, or `web-worker`
//! for transport support.

pub mod config;
pub mod error;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
pub mod host;
pub mod merge;
pub mod object;
pub mod pack;
pub mod paths;
pub mod pkt;
pub mod protocol;
pub mod sync;
#[cfg(any(test, feature = "fuzzing"))]
pub mod testing;
pub mod tree;

#[cfg(feature = "ssh")]
pub mod rpc;
#[cfg(feature = "ssh")]
pub mod ssh;
#[cfg(feature = "ssh")]
pub mod ssh_keys;
#[cfg(feature = "tls-http")]
pub mod tls_http;
#[cfg(all(target_arch = "wasm32", feature = "web-worker"))]
pub mod web_worker;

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
    resolve_document_conflict, synchronize, synchronize_with, try_inspect_workspace,
};

#[cfg(any(feature = "ssh", feature = "tls-http"))]
mod transport {
    use std::fmt;
    use std::future::Future;
    use std::pin::Pin;

    /// Maximum body or response size accepted by transport operations (64 MiB).
    pub const MAX_TRANSFER_BYTES: usize = 64 << 20;

    /// Errors produced by the pure-Rust Git transport layer.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum TransportError {
        InvalidInput(String),
        Io(String),
        Tls(String),
        Http(String),
        Ssh(String),
        AuthFailed(String),
        Limit(String),
        /// Server presented a host key that was not yet pinned by the user.
        UntrustedHostKey {
            algorithm: String,
            fingerprint: String,
            well_known_host: Option<String>,
        },
        /// Server host key did not match the pinned fingerprint (possible MITM).
        HostKeyMismatch {
            expected: String,
            actual: String,
            algorithm: String,
        },
    }

    impl fmt::Display for TransportError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
                Self::Io(msg) => write!(f, "transport I/O error: {msg}"),
                Self::Tls(msg) => write!(f, "TLS error: {msg}"),
                Self::Http(msg) => write!(f, "HTTP error: {msg}"),
                Self::Ssh(msg) => write!(f, "SSH error: {msg}"),
                Self::AuthFailed(msg) => write!(f, "authentication failed: {msg}"),
                Self::Limit(msg) => write!(f, "limit exceeded: {msg}"),
                Self::UntrustedHostKey {
                    algorithm,
                    fingerprint,
                    ..
                } => write!(f, "untrusted SSH host key ({algorithm}): {fingerprint}"),
                Self::HostKeyMismatch {
                    expected, actual, ..
                } => write!(
                    f,
                    "SSH host key mismatch: expected {expected}, got {actual}"
                ),
            }
        }
    }

    impl std::error::Error for TransportError {}

    /// Boxed single-threaded future (compatible with both native and wasm32).
    pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

    /// Minimal async bidirectional byte stream (implemented by Desktop TCP,
    /// Web WebSocket relay streams, and in-memory test duplexes).
    pub trait ByteStream {
        /// Reads the next non-empty chunk, or `Ok(None)` on clean EOF.
        fn read_chunk(&mut self) -> LocalFuture<'_, Result<Option<Vec<u8>>, TransportError>>;
        /// Writes all of `data` to the underlying stream.
        fn write_all<'a>(
            &'a mut self,
            data: &'a [u8],
        ) -> LocalFuture<'a, Result<(), TransportError>>;
        /// Closes the stream cleanly.
        fn close(&mut self) -> LocalFuture<'_, Result<(), TransportError>>;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub struct TokioTcpByteStream {
        stream: tokio::net::TcpStream,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl TokioTcpByteStream {
        pub async fn connect(host: &str, port: u16) -> Result<Self, TransportError> {
            let addr = format!("{host}:{port}");
            let stream = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                tokio::net::TcpStream::connect(&addr),
            )
            .await
            .map_err(|_| TransportError::Io(format!("timed out connecting to {addr}")))?
            .map_err(|e| TransportError::Io(format!("connect {addr}: {e}")))?;
            let _ = stream.set_nodelay(true);
            Ok(Self { stream })
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl ByteStream for TokioTcpByteStream {
        fn read_chunk(&mut self) -> LocalFuture<'_, Result<Option<Vec<u8>>, TransportError>> {
            use tokio::io::AsyncReadExt as _;
            Box::pin(async move {
                let mut buf = vec![0u8; 32 * 1024];
                let n = self
                    .stream
                    .read(&mut buf)
                    .await
                    .map_err(|e| TransportError::Io(e.to_string()))?;
                if n == 0 {
                    Ok(None)
                } else {
                    buf.truncate(n);
                    Ok(Some(buf))
                }
            })
        }

        fn write_all<'a>(
            &'a mut self,
            data: &'a [u8],
        ) -> LocalFuture<'a, Result<(), TransportError>> {
            use tokio::io::AsyncWriteExt as _;
            Box::pin(async move {
                self.stream
                    .write_all(data)
                    .await
                    .map_err(|e| TransportError::Io(e.to_string()))?;
                self.stream
                    .flush()
                    .await
                    .map_err(|e| TransportError::Io(e.to_string()))
            })
        }

        fn close(&mut self) -> LocalFuture<'_, Result<(), TransportError>> {
            use tokio::io::AsyncWriteExt as _;
            Box::pin(async move {
                let _ = self.stream.shutdown().await;
                Ok(())
            })
        }
    }
}

#[cfg(any(feature = "ssh", feature = "tls-http"))]
pub use transport::{ByteStream, LocalFuture, MAX_TRANSFER_BYTES, TransportError};

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "ssh", feature = "tls-http")
))]
pub use transport::TokioTcpByteStream;
