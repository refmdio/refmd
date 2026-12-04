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
    Credentials,
    Notifications,
}

impl Capability {
    /// The capability needed to request `url`, if it is an HTTPS URL.
    pub fn network_for(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        if host.is_empty() || host.contains('@') {
            return None;
        }
        Some(Self::Network(format!(
            "https://{}",
            host.to_ascii_lowercase()
        )))
    }
}

impl From<Capability> for String {
    fn from(capability: Capability) -> Self {
        match capability {
            Capability::ReadDocuments => "documents:read".into(),
            Capability::WriteDocuments => "documents:write".into(),
            Capability::Network(origin) => format!("network:{origin}"),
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

        let grants = Grants([Capability::ReadDocuments].into());
        assert!(grants.exposes_documents_with(&Capability::Network("https://example.com".into())));
        assert!(
            !Grants::default()
                .exposes_documents_with(&Capability::Network("https://example.com".into()))
        );
    }
}
