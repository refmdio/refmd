//! Decentralized full-mesh federation and Content-Addressed Key DAG
//! structures, state resolution, and S2S authentication (Phase 2).
//!
//! Legacy v1 structures remain frozen and read-only for transparent migration
//! of existing workspaces; all new writes use the v2 DAG and `refmd.v2.*`
//! cryptographic domain separation labels defined here.

pub mod dag;
pub mod keys;
pub mod s2s;
pub mod state_res;
pub mod view;

#[cfg(test)]
mod tests;

pub use dag::*;
pub use keys::*;
pub use s2s::*;
pub use state_res::*;
pub use view::*;

/// Maximum length of a canonical server name (`host` or `host:port`), in bytes.
pub const MAX_SERVER_NAME: usize = 255;

/// Maximum length of a federated handle localpart (`@localpart:server_name`).
pub const MAX_LOCALPART: usize = 32;

/// Minimum length of a federated handle localpart.
pub const MIN_LOCALPART: usize = 3;

/// Reserved localparts that cannot be claimed as user handles.
const RESERVED_LOCALPARTS: &[&str] = &[
    "admin",
    "administrator",
    "root",
    "system",
    "postmaster",
    "hostmaster",
    "webmaster",
    "security",
    "abuse",
    "support",
    "noreply",
    "no-reply",
    "refmd",
    "federation",
    "server",
];

/// Validates a canonical lowercase server name (`example.com` or
/// `example.com:8448`).
///
/// Rejects uppercase ASCII, IP literals (IPv4/IPv6), leading/trailing dots,
/// empty labels, whitespace, userinfo, paths, and port 0 or > 65535.
pub fn is_valid_server_name(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_SERVER_NAME {
        return false;
    }
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    let (host, port) = match text.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') || p.is_empty() || p.len() > 5 || p.starts_with('0') {
                return false;
            }
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Ok(port_num) = p.parse::<u16>() else {
                return false;
            };
            if port_num != 443 && port_num < 1024 {
                return false;
            }
            (h, Some(port_num))
        }
        None => (text, None),
    };
    let _ = port;
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    // Reject bare IPv4 literals, non-decimal IPv4 (e.g. 0x7f.0.0.1), all-numeric
    // TLDs, and bracketed IPv6.
    if host.contains('[') || host.contains(']') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    if labels
        .last()
        .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    for label in labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let b = label.as_bytes();
        if b[0] == b'-' || b[b.len() - 1] == b'-' {
            return false;
        }
        if !b
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        {
            return false;
        }
    }
    true
}

/// Validates a canonical lowercase handle localpart (`[a-z0-9._-]`, 3..=32 chars,
/// alphanumeric start/end, no consecutive dots, not reserved).
pub fn is_valid_handle_localpart(localpart: &str) -> bool {
    let bytes = localpart.as_bytes();
    if bytes.len() < MIN_LOCALPART || bytes.len() > MAX_LOCALPART {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if localpart.contains("..") {
        return false;
    }
    if !bytes
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(*c, b'.' | b'_' | b'-'))
    {
        return false;
    }
    !RESERVED_LOCALPARTS.contains(&localpart)
}

/// A parsed Matrix-style federated user handle: `@localpart:server_name`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FederatedHandle {
    pub localpart: String,
    pub server_name: String,
}

impl FederatedHandle {
    /// Parses `@localpart:server_name` into a canonical lowercase handle.
    ///
    /// Notice that RefMD's CLI uses `@<22-char-base64url>` for protocol IDs;
    /// requiring `:` cleanly distinguishes federated handles from protocol IDs.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        let rest = trimmed.strip_prefix('@')?;
        let (raw_local, raw_server) = rest.split_once(':')?;
        let localpart = raw_local.to_ascii_lowercase();
        let server_name = raw_server.to_ascii_lowercase();
        if !is_valid_handle_localpart(&localpart) {
            return None;
        }
        if !is_valid_server_name(server_name.as_bytes()) {
            return None;
        }
        Some(Self {
            localpart,
            server_name,
        })
    }

    /// Formats the canonical `@localpart:server_name` string.
    pub fn to_canonical(&self) -> String {
        format!("@{}:{}", self.localpart, self.server_name)
    }
}

impl core::fmt::Display for FederatedHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "@{}:{}", self.localpart, self.server_name)
    }
}
