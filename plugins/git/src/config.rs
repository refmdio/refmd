//! Configuration, settings, and synchronization state (docs/plugins/git.md).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::protocol::Auth;

/// The repository a workspace synchronizes with. It is kept in the
/// workspace's plugin data, shared by the workspace's members, or given in the
/// device settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The HTTPS URL of the repository.
    pub url: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    /// The folder of the repository that holds the workspace, empty for the
    /// whole repository.
    #[serde(default)]
    pub folder: String,
    /// The user name for HTTP Basic authentication. Without one, the secret
    /// is sent as a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

fn default_branch() -> String {
    "main".into()
}

impl Config {
    /// Checks the configuration and normalizes the folder.
    pub fn validated(mut self) -> Result<Self, String> {
        self.url = self.url.trim().trim_end_matches('/').to_owned();
        let rest = self
            .url
            .strip_prefix("https://")
            .ok_or("The repository URL must start with https://")?;
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() || host.contains('@') || !rest.contains('/') {
            return Err("The repository URL needs a host and a path, without credentials".into());
        }
        self.branch = self.branch.trim().to_owned();
        if self.branch.is_empty()
            || self
                .branch
                .contains(['~', '^', ':', '?', '*', '[', '\\', ' '])
            || self.branch.contains("..")
        {
            return Err("The branch name is not valid".into());
        }
        let folder: Vec<&str> = self
            .folder
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if folder
            .iter()
            .any(|part| *part == "." || *part == ".." || part.eq_ignore_ascii_case(".git"))
        {
            return Err("The folder must be a path inside the repository".into());
        }
        self.folder = folder.join("/");
        self.username = self
            .username
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        Ok(self)
    }

    /// The origin to grant as `network:{origin}`.
    pub fn origin(&self) -> String {
        let rest = self.url.strip_prefix("https://").unwrap_or(&self.url);
        format!(
            "https://{}",
            rest.split('/').next().unwrap_or("").to_ascii_lowercase()
        )
    }

    pub fn auth(&self, secret: Option<String>) -> Auth {
        match (secret, &self.username) {
            (None, _) => Auth::None,
            (Some(secret), Some(username)) => Auth::Basic {
                username: username.clone(),
                password: secret,
            },
            (Some(secret), None) => Auth::Bearer(secret),
        }
    }
}

/// The plugin's device settings, from `plugin.activate`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub author_name: Option<String>,
    #[serde(default)]
    pub author_email: Option<String>,
    /// Repositories by workspace, used when the workspace's plugin data has
    /// none.
    #[serde(default)]
    pub workspaces: BTreeMap<String, Config>,
}

impl Settings {
    pub fn author(&self) -> (String, String) {
        (
            self.author_name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "RefMD".into()),
            self.author_email
                .clone()
                .filter(|email| !email.trim().is_empty())
                .unwrap_or_else(|| "refmd@localhost".into()),
        )
    }
}

/// A document file as of the last synchronization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    /// The blob identifier of the file's content.
    pub blob: String,
    pub document: String,
    /// The document's location in the workspace, its folder titles and title.
    pub location: String,
}

/// What the last synchronization recorded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The commit of the last synchronization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The committer time of that commit.
    #[serde(default)]
    pub time: i64,
    /// Document files by path inside the folder.
    #[serde(default)]
    pub files: BTreeMap<String, FileState>,
    /// Documents whose files were deleted in the repository, which are no
    /// longer exported.
    #[serde(default)]
    pub excluded: BTreeSet<String>,
}

/// The workspace's plugin data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Config>,
    #[serde(default)]
    pub state: State,
}

/// The name under which a workspace's secret is stored with
/// `credentials.set`.
pub fn credential_name(workspace: &str) -> String {
    format!("workspace:{workspace}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configurations_are_validated_and_normalized() {
        let config = Config {
            url: " https://example.com/team/notes.git/ ".into(),
            branch: "main".into(),
            folder: "/docs//notes/".into(),
            username: Some(" ".into()),
        }
        .validated()
        .unwrap();
        assert_eq!(config.url, "https://example.com/team/notes.git");
        assert_eq!(config.folder, "docs/notes");
        assert_eq!(config.username, None);
        assert_eq!(config.origin(), "https://example.com");
        for bad in [
            "http://example.com/x",
            "https://user@example.com/x",
            "https://example.com",
        ] {
            assert!(
                Config {
                    url: bad.into(),
                    branch: "main".into(),
                    ..Config::default()
                }
                .validated()
                .is_err(),
                "{bad}"
            );
        }
        assert!(
            Config {
                url: "https://e.com/x".into(),
                branch: "a..b".into(),
                ..Config::default()
            }
            .validated()
            .is_err()
        );
        assert!(
            Config {
                url: "https://e.com/x".into(),
                branch: "main".into(),
                folder: "a/../b".into(),
                ..Config::default()
            }
            .validated()
            .is_err()
        );
    }

    #[test]
    fn secrets_become_basic_or_bearer_authentication() {
        let config = Config {
            url: "https://e.com/x".into(),
            branch: "main".into(),
            ..Config::default()
        };
        assert_eq!(config.auth(Some("t".into())), Auth::Bearer("t".into()));
        let config = Config {
            username: Some("ada".into()),
            ..config
        };
        assert_eq!(
            config.auth(Some("p".into())),
            Auth::Basic {
                username: "ada".into(),
                password: "p".into()
            }
        );
        assert_eq!(config.auth(None), Auth::None);
    }
}
