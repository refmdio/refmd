//! Capabilities that users grant to plugins (docs/plugins.md, section 3).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// A capability.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Capability {
    ReadDocuments,
    WriteDocuments,
    WriteComments,
    /// Network requests to one origin: `https://<host>[:<port>]` or an
    /// explicit-port loopback origin `http://(127.0.0.1|[::1]|localhost):<port>`.
    Network(String),
    /// In a manifest, `network:user`: origins that the user chooses when
    /// granting, each recorded as [`Capability::Network`].
    UserNetwork,
    Credentials,
    Notifications,
}

/// Whether `host` (lowercase, with or without IPv6 brackets) is one of the
/// three supported local loopback identifiers (`localhost`, `127.0.0.1`, `[::1]`).
pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "[::1]" | "::1"
    )
}

/// Parses `(scheme, lowercase_host, explicit_port)` from a URL or origin string,
/// enforcing RFC-compliant host/port syntax without userinfo, control bytes, or
/// leading-zero ports.
fn parse_network_endpoint(url: &str) -> Option<(&'static str, String, Option<u16>)> {
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        ("https", rest)
    } else {
        let rest = url.strip_prefix("http://")?;
        ("http", rest)
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    let (host, port_str) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = authority[..=close].to_ascii_lowercase();
        let after = &authority[close + 1..];
        let port = if after.is_empty() {
            None
        } else {
            Some(after.strip_prefix(':')?)
        };
        (host, port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return None;
        }
        match authority.split_once(':') {
            Some((name, port)) => {
                if port.contains(':') {
                    return None;
                }
                (name.to_ascii_lowercase(), Some(port))
            }
            None => (authority.to_ascii_lowercase(), None),
        }
    };
    let port = match port_str {
        Some(raw) => {
            if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed = raw.parse::<u16>().ok().filter(|&p| p > 0)?;
            Some(parsed)
        }
        None => None,
    };
    let host_ok = host == "[::1]" || is_valid_host_name(&host);
    if !host_ok {
        return None;
    }
    Some((scheme, host, port))
}

/// Whether `target_url` targets `forbidden_origin` (RefMD's own server or web
/// client origin), including cross-alias or cross-scheme loopback equivalence on
/// the same effective port (e.g., `http://127.0.0.1:4000` vs `http://localhost:4000`
/// vs `http://[::1]:4000`).
pub fn is_forbidden_target_origin(target_url: &str, forbidden_origin: &str) -> bool {
    let forbidden_trimmed = forbidden_origin.trim();
    if forbidden_trimmed.is_empty() {
        return false;
    }
    let Some((f_scheme, f_host, f_port_opt)) = parse_network_endpoint(forbidden_trimmed) else {
        return false;
    };
    let Some((t_scheme, t_host, t_port_opt)) = parse_network_endpoint(target_url.trim()) else {
        return true;
    };
    let effective_port = |scheme: &str, port: Option<u16>| -> u16 {
        port.unwrap_or(if scheme == "https" { 443 } else { 80 })
    };
    let f_port = effective_port(f_scheme, f_port_opt);
    let t_port = effective_port(t_scheme, t_port_opt);
    if t_scheme == f_scheme && t_host == f_host && t_port == f_port {
        return true;
    }
    is_loopback_host(&t_host) && is_loopback_host(&f_host) && t_port == f_port
}

/// Whether `a` and `b` share the exact same `(scheme, host, effective_port)`
/// origin, treating implicit default ports (`80` for `http`, `443` for `https`)
/// as equal to explicit `:80` / `:443` after browser URL normalization.
pub(crate) fn same_network_origin(a: &str, b: &str) -> bool {
    let (Some((a_scheme, a_host, a_port)), Some((b_scheme, b_host, b_port))) = (
        parse_network_endpoint(a.trim()),
        parse_network_endpoint(b.trim()),
    ) else {
        return false;
    };
    let effective_port = |scheme: &str, port: Option<u16>| -> u16 {
        port.unwrap_or(if scheme == "https" { 443 } else { 80 })
    };
    a_scheme == b_scheme
        && a_host == b_host
        && effective_port(a_scheme, a_port) == effective_port(b_scheme, b_port)
}

impl Capability {
    /// The capability needed to request `url`: either `https://<host>[:<port>]`
    /// or an explicit-port local loopback URL
    /// `http://(127.0.0.1|[::1]|localhost):<port>`.
    pub fn network_for(url: &str) -> Option<Self> {
        let (scheme, host, port) = parse_network_endpoint(url)?;
        match scheme {
            "https" => {
                let origin = match port {
                    Some(port) => format!("https://{host}:{port}"),
                    None => format!("https://{host}"),
                };
                Some(Self::Network(origin))
            }
            "http" => {
                let port = port?;
                if !matches!(host.as_str(), "127.0.0.1" | "[::1]" | "localhost") {
                    return None;
                }
                Some(Self::Network(format!("http://{host}:{port}")))
            }
            _ => None,
        }
    }

    /// The network capability for an HTTPS origin or explicit-port local
    /// loopback HTTP origin that a user entered, as an origin or as any URL of
    /// it, such as `https://api.example.com/v1` or `http://localhost:11434`.
    pub fn user_origin(input: &str) -> Option<Self> {
        Self::network_for(input.trim())
    }

    /// Whether this capability grants unencrypted `http://` access to a local
    /// loopback port on the user's device.
    pub fn is_unencrypted_loopback(&self) -> bool {
        matches!(self, Self::Network(origin) if origin.starts_with("http://"))
    }
}

fn is_valid_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl From<Capability> for String {
    fn from(capability: Capability) -> Self {
        match capability {
            Capability::ReadDocuments => "documents:read".into(),
            Capability::WriteDocuments => "documents:write".into(),
            Capability::WriteComments => "comments:write".into(),
            Capability::Network(origin) => format!("network:{origin}"),
            Capability::UserNetwork => "network:user".into(),
            Capability::Credentials => "credentials".into(),
            Capability::Notifications => "notifications".into(),
        }
    }
}

impl TryFrom<String> for Capability {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        match text.as_str() {
            "documents:read" => Ok(Self::ReadDocuments),
            "documents:write" => Ok(Self::WriteDocuments),
            "comments:write" => Ok(Self::WriteComments),
            "credentials" => Ok(Self::Credentials),
            "notifications" => Ok(Self::Notifications),
            "network:user" => Ok(Self::UserNetwork),
            other => match other.strip_prefix("network:") {
                Some(origin) => match Self::network_for(origin) {
                    Some(capability)
                        if capability == Self::Network(origin.to_ascii_lowercase()) =>
                    {
                        Ok(capability)
                    }
                    _ => Err(format!("invalid origin {origin}")),
                },
                None => Err(format!("unknown capability {other}")),
            },
        }
    }
}

/// The capabilities a user has granted to a plugin on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grants(pub BTreeSet<Capability>);

impl Grants {
    pub fn allows(&self, capability: &Capability) -> bool {
        self.0.contains(capability)
    }

    /// Whether granting `capability` lets the plugin send document plaintext
    /// to a network origin, which the client tells the user (threat model,
    /// N13).
    pub fn exposes_documents_with(&self, capability: &Capability) -> bool {
        let network = |capability: &Capability| matches!(capability, Capability::Network(_));
        match capability {
            Capability::ReadDocuments => self.0.iter().any(network),
            Capability::Network(_) => self.allows(&Capability::ReadDocuments),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_round_trip_and_origins_are_exact() {
        for text in [
            "documents:read",
            "documents:write",
            "credentials",
            "notifications",
            "network:https://api.github.com",
        ] {
            let capability = Capability::try_from(text.to_owned()).unwrap();
            assert_eq!(String::from(capability), text);
        }
        assert!(Capability::try_from("network:http://example.com".to_owned()).is_err());
        assert!(Capability::try_from("network:https://example.com/path".to_owned()).is_err());
        assert_eq!(
            Capability::network_for("https://API.github.com/repos?x"),
            Some(Capability::Network("https://api.github.com".into()))
        );
        assert_eq!(Capability::network_for("https://user@example.com/"), None);
        assert_eq!(
            Capability::try_from("network:user".to_owned()),
            Ok(Capability::UserNetwork)
        );
        assert_eq!(String::from(Capability::UserNetwork), "network:user");
        assert_eq!(
            Capability::user_origin(" https://Git.Example.com:8443/team/notes.git "),
            Some(Capability::Network("https://git.example.com:8443".into()))
        );
        for invalid in [
            "http://example.com",
            "https://",
            "https://exa mple.com",
            "https://example.com:99999",
            "https://user@example.com",
            "example.com",
        ] {
            assert_eq!(Capability::user_origin(invalid), None, "{invalid}");
        }

        let grants = Grants([Capability::ReadDocuments].into());
        assert!(grants.exposes_documents_with(&Capability::Network("https://example.com".into())));
        assert!(
            !Grants::default()
                .exposes_documents_with(&Capability::Network("https://example.com".into()))
        );
    }

    #[test]
    fn explicit_port_loopback_http_capabilities_and_forbidden_origin_aliases() {
        // Equivalence partitions & port boundary values (1, 11434, 65535) for
        // the three allowed loopback hosts.
        for (raw, expected) in [
            ("network:http://127.0.0.1:1", "http://127.0.0.1:1"),
            ("network:http://127.0.0.1:11434", "http://127.0.0.1:11434"),
            ("network:http://[::1]:11434", "http://[::1]:11434"),
            ("network:http://localhost:65535", "http://localhost:65535"),
            ("network:https://[::1]:8443", "https://[::1]:8443"),
            ("network:https://[::1]", "https://[::1]"),
        ] {
            let cap = Capability::try_from(raw.to_owned()).expect(raw);
            assert_eq!(cap, Capability::Network(expected.to_owned()));
            assert_eq!(String::from(cap.clone()), raw);
            assert_eq!(
                cap.is_unencrypted_loopback(),
                expected.starts_with("http://")
            );
        }

        assert_eq!(
            Capability::network_for("http://LOCALHOST:11434/api/chat?stream=false"),
            Some(Capability::Network("http://localhost:11434".into()))
        );
        assert_eq!(
            Capability::user_origin("  http://[::1]:11434/v1/models  "),
            Some(Capability::Network("http://[::1]:11434".into()))
        );

        // Rejected boundaries: missing port, port 0, leading zero, >65535,
        // non-loopback IPv4/IPv6, subdomains of localhost, remote plain HTTP,
        // userinfo, path in capability declaration.
        for rejected in [
            "http://localhost",
            "http://localhost/",
            "http://127.0.0.1",
            "http://[::1]",
            "http://localhost:0",
            "http://localhost:01143",
            "http://localhost:65536",
            "http://127.0.0.2:11434",
            "http://[::2]:11434",
            "http://sub.localhost:11434",
            "http://localhost.:11434",
            "http://example.com:11434",
            "http://user@localhost:11434",
            "https://[::2]:8443",
            "https://example.com:0",
            "https://example.com:0443",
            "https://example.com:65536",
        ] {
            assert_eq!(Capability::network_for(rejected), None, "{rejected}");
            assert_eq!(Capability::user_origin(rejected), None, "{rejected}");
            assert!(
                Capability::try_from(format!("network:{rejected}")).is_err(),
                "{rejected}"
            );
        }
        assert!(Capability::try_from("network:http://localhost:11434/api".to_owned()).is_err());

        // Self-origin and cross-alias loopback protection on the same port.
        assert!(is_forbidden_target_origin(
            "https://app.refmd.io/api/v1",
            "https://app.refmd.io"
        ));
        assert!(!is_forbidden_target_origin(
            "https://api.github.com/repos",
            "https://app.refmd.io"
        ));
        // RefMD running on http://localhost:4000 blocks localhost, 127.0.0.1,
        // and [::1] on port 4000 (both http and https), while allowing port 11434.
        for alias in [
            "http://localhost:4000/socket",
            "http://127.0.0.1:4000/api",
            "http://[::1]:4000/api",
            "https://127.0.0.1:4000/api",
        ] {
            assert!(
                is_forbidden_target_origin(alias, "http://localhost:4000"),
                "{alias}"
            );
        }
        assert!(!is_forbidden_target_origin(
            "http://127.0.0.1:11434/api/chat",
            "http://localhost:4000"
        ));
        assert!(!is_forbidden_target_origin(
            "http://127.0.0.1:11434/api/chat",
            ""
        ));
        assert_eq!(
            Capability::try_from("comments:write".to_owned()),
            Ok(Capability::WriteComments)
        );
        assert_eq!(String::from(Capability::WriteComments), "comments:write");
    }
}
