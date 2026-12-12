//! Capabilities that users grant to plugins (docs/plugins.md, section 3).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// A capability.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Capability {
    ReadDocuments,
    WriteDocuments,
    /// HTTPS requests to one origin, such as `https://api.github.com`.
    Network(String),
    /// In a manifest, `network:user`: origins that the user chooses when
    /// granting, each recorded as [`Capability::Network`].
    UserNetwork,
    Credentials,
    Notifications,
}

impl Capability {
    /// The capability needed to request `url`, if it is an HTTPS or SSH URL.
    pub fn network_for(url: &str) -> Option<Self> {
        if let Some(rest) = url.strip_prefix("https://") {
            let host = rest.split(['/', '?', '#']).next()?;
            if host.is_empty() || host.contains('@') {
                return None;
            }
            return Some(Self::Network(format!(
                "https://{}",
                host.to_ascii_lowercase()
            )));
        }
        if let Some(rest) = url.strip_prefix("ssh://") {
            let authority = rest.split(['/', '?', '#']).next()?;
            let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
            if host_port.is_empty() {
                return None;
            }
            let (host, port) = match host_port.rsplit_once(':') {
                Some((h, p)) => (h, p.parse::<u16>().ok()?),
                None => (host_port, 22),
            };
            return Self::ssh_for(host, port);
        }
        None
    }

    /// The capability needed to connect via SSH to `host:port`.
    pub fn ssh_for(host: &str, port: u16) -> Option<Self> {
        let host = host.trim().to_ascii_lowercase();
        if host.is_empty() || port == 0 || !is_valid_host_name(&host) {
            return None;
        }
        if port == 22 {
            Some(Self::Network(format!("ssh://{host}")))
        } else {
            Some(Self::Network(format!("ssh://{host}:{port}")))
        }
    }

    /// The network capability for an origin that a user entered, as an
    /// origin or as any URL of it, such as `https://git.example.com/team/x`,
    /// `ssh://git@github.com/team/x.git`, or `git@github.com:team/x.git`.
    pub fn user_origin(input: &str) -> Option<Self> {
        let input = input.trim();
        if let Some(capability) = Self::network_for(input) {
            let Self::Network(origin) = &capability else {
                return None;
            };
            if let Some(host) = origin.strip_prefix("https://") {
                let (name, port) = match host.rsplit_once(':') {
                    Some((name, port)) => (name, Some(port)),
                    None => (host, None),
                };
                let valid_port =
                    port.is_none_or(|port| port.parse::<u16>().is_ok_and(|port| port > 0));
                return (is_valid_host_name(name) && valid_port).then_some(capability);
            }
            return Some(capability);
        }
        // SCP-style SSH URL: `[user@]host:path`
        if !input.contains("://")
            && let Some((lhs, rhs)) = input.split_once(':')
            && !rhs.is_empty()
        {
            let host = lhs.rsplit_once('@').map_or(lhs, |(_, h)| h);
            return Self::ssh_for(host, 22);
        }
        None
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
        assert_eq!(
            Capability::user_origin("git@github.com:org/notes.git"),
            Some(Capability::Network("ssh://github.com".into()))
        );
        assert_eq!(
            Capability::user_origin("ssh://git@git.example.com:2222/org/notes.git"),
            Some(Capability::Network("ssh://git.example.com:2222".into()))
        );
        assert_eq!(
            Capability::try_from("network:ssh://github.com".to_owned()),
            Ok(Capability::Network("ssh://github.com".into()))
        );
    }
}
