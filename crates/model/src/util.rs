//! Shared constants, base64url encoding, calendar math, filename sanitization,
//! and UTF-8 diffing helpers used across the client UI, engine, and worker.

use base64ct::{Base64UrlUnpadded, Encoding};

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

/// Maximum size (2 MiB) of a `.refmd-theme` package synced across devices via
/// E2EE `AccountPreferences`.
pub const MAX_SYNCED_THEME_BYTES: usize = 2 * 1024 * 1024;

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

/// A workspace permission bit (authorization, section 1).
///
/// Mirrors `refmd_protocol::authorization::Permission` without pulling
/// cryptographic protocol code into the Web UI bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Permission {
    Edit = 0,
    Delete = 1,
    Purge = 2,
    Comment = 3,
    ManageComments = 4,
    Share = 5,
    ManageSharing = 6,
    Publish = 7,
    ViewAudit = 8,
    ManageMembers = 9,
    ManageRoles = 10,
    ManageWorkspace = 11,
    Automation = 12,
    PersonalPlugins = 13,
    Export = 14,
}

impl Permission {
    /// Every permission, in bit order.
    pub const ALL: [Self; 15] = [
        Self::Edit,
        Self::Delete,
        Self::Purge,
        Self::Comment,
        Self::ManageComments,
        Self::Share,
        Self::ManageSharing,
        Self::Publish,
        Self::ViewAudit,
        Self::ManageMembers,
        Self::ManageRoles,
        Self::ManageWorkspace,
        Self::Automation,
        Self::PersonalPlugins,
        Self::Export,
    ];

    /// The single-bit mask of this permission.
    pub const fn bit(self) -> u16 {
        1 << (self as u8)
    }

    /// The combined bitmask of `permissions`.
    pub fn bits_of(permissions: &[Self]) -> u16 {
        permissions
            .iter()
            .fold(0, |bits, permission| bits | permission.bit())
    }
}

/// Whether `url` is a syntactically valid password-protected share link
/// (`#p.<base64url>`). Does not perform any cryptographic operations.
pub fn is_password_protected_share_url(url: &str) -> bool {
    const PASSWORD_FRAGMENT_PREFIX: &str = "p.";
    const PASSWORD_PAYLOAD_LEN: usize = 16 + 12 + 32 + 16;

    let (loopback_http, rest) = match url.strip_prefix("https://") {
        Some(rest) => (false, rest),
        None => match url.strip_prefix("http://") {
            Some(rest) => (true, rest),
            None => return false,
        },
    };
    let Some((host, rest)) = rest.split_once("/s/") else {
        return false;
    };
    if host.is_empty() || host.contains('/') || (loopback_http && !is_loopback_host(host)) {
        return false;
    }
    let Some((path, fragment)) = rest.split_once('#') else {
        return false;
    };
    let Some((workspace, link)) = path.split_once('/') else {
        return false;
    };
    if decode_id(workspace).is_none() || decode_id(link).is_none() {
        return false;
    }
    let Some(encoded) = fragment.strip_prefix(PASSWORD_FRAGMENT_PREFIX) else {
        return false;
    };
    let mut buffer = [0u8; PASSWORD_PAYLOAD_LEN];
    Base64UrlUnpadded::decode(encoded, &mut buffer)
        .is_ok_and(|decoded| decoded.len() == PASSWORD_PAYLOAD_LEN)
}

fn is_loopback_host(host: &str) -> bool {
    let bytes = host.as_bytes();
    if bytes.is_empty()
        || bytes
            .iter()
            .any(|&b| matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#') || b <= b' ')
    {
        return false;
    }
    let valid_port = |port: &str| {
        !port.is_empty()
            && port.len() <= 5
            && !port.starts_with('0')
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p >= 1)
    };
    if let Some(rest) = host.strip_prefix("[::1]") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(valid_port);
    }
    if host.starts_with('[') {
        return false;
    }
    let mut parts = host.split(':');
    let name = parts.next().unwrap_or("");
    if let Some(port) = parts.next()
        && (parts.next().is_some() || !valid_port(port))
    {
        return false;
    }
    if name == "localhost" {
        return true;
    }
    let octets: Vec<&str> = name.split('.').collect();
    octets.len() == 4
        && octets[0] == "127"
        && octets.iter().all(|o| {
            !o.is_empty()
                && o.len() <= 3
                && o.bytes().all(|b| b.is_ascii_digit())
                && o.parse::<u8>().is_ok()
        })
}

#[cfg(test)]
mod loopback_tests {
    use super::is_loopback_host;

    #[test]
    fn loopback_host_rejects_userinfo_and_malformed_ipv4() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("localhost:4000"));
        assert!(is_loopback_host("127.0.0.1:4000"));
        assert!(is_loopback_host("[::1]:4000"));
        assert!(!is_loopback_host("[::1]@evil.com"));
        assert!(!is_loopback_host("[::1].evil.com"));
        assert!(!is_loopback_host("127.evil.co.uk"));
        assert!(!is_loopback_host("127.0.0.256"));
        assert!(!is_loopback_host("localhost@evil.com"));
    }
}
