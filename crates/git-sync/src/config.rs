//! Configuration, settings, and synchronization state (docs/plugins/git.md).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::protocol::Auth;

/// Parsed remote transport target derived from [`Config::url`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTarget {
    Https(String),
    Ssh(SshTarget),
}

/// Parsed SSH Git remote target (`ssh://[user@]host[:port]/path` or `user@host:path`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTarget {
    pub username: String,
    pub host: String,
    pub port: u16,
    pub repo_path: String,
}

/// The repository a workspace synchronizes with. It is kept in the
/// workspace's plugin data, shared by the workspace's members, or given in the
/// device settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The HTTPS or SSH URL of the repository (`https://...`, `ssh://...`, or
    /// `git@host:org/repo.git`).
    pub url: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    /// The folder of the repository that holds the workspace, empty for the
    /// whole repository.
    #[serde(default)]
    pub folder: String,
    /// The user name for HTTP Basic authentication (or SSH username override).
    /// For HTTPS without one, the secret is sent as a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Pinned SSH server host key fingerprint (`SHA256:...`), shared in the
    /// workspace's encrypted plugin data so all devices verify the same host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    /// Selected workspace document IDs (`"{workspace}.{resource}"`) when
    /// synchronizing a subset of the workspace. `None` (with empty
    /// [`Self::included_folders`]) synchronizes the entire workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_documents: Option<BTreeSet<String>>,
    /// Selected workspace folder IDs (`"{workspace}.{folder}"`) when
    /// synchronizing a subset of the workspace. Any Markdown document inside a
    /// selected folder (at any depth, including newly created notes) is
    /// synchronized.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub included_folders: BTreeSet<String>,
}

fn default_branch() -> String {
    "main".into()
}

/// Parses `url` into an HTTPS or SSH remote target.
pub fn parse_remote_target(
    raw_url: &str,
    username_override: Option<&str>,
) -> Result<RemoteTarget, String> {
    let url = raw_url.trim().trim_end_matches('/');
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() || host.contains('@') || !rest.contains('/') {
            return Err("The repository URL needs a host and a path, without credentials".into());
        }
        return Ok(RemoteTarget::Https(url.to_owned()));
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest
            .split_once('/')
            .ok_or("The SSH repository URL needs a host and a path")?;
        if path.is_empty() {
            return Err("The SSH repository URL needs a repository path".into());
        }
        let (url_user, host_port) = match authority.rsplit_once('@') {
            Some((u, hp)) => (Some(u), hp),
            None => (None, authority),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (
                h,
                p.parse::<u16>()
                    .ok()
                    .filter(|&p| p > 0)
                    .ok_or("The SSH port is not valid")?,
            ),
            None => (host_port, 22),
        };
        if !valid_host(host) {
            return Err("The SSH host name is not valid".into());
        }
        let username = url_user
            .filter(|u| !u.is_empty())
            .or_else(|| username_override.filter(|u| !u.is_empty()))
            .unwrap_or("git")
            .to_owned();
        let repo_path = if let Some(tilde) = path.strip_prefix("~/") {
            format!("~/{tilde}")
        } else {
            format!("/{path}")
        };
        return Ok(RemoteTarget::Ssh(SshTarget {
            username,
            host: host.to_ascii_lowercase(),
            port,
            repo_path,
        }));
    }
    // SCP-style SSH URL: `[user@]host:org/repo.git` or `[user@]host:/abs/repo.git`
    if !url.contains("://")
        && let Some((lhs, path)) = url.split_once(':')
    {
        let (url_user, host) = match lhs.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, lhs),
        };
        let repo_path = path.trim().to_owned();
        if !valid_host(host) || repo_path.is_empty() {
            return Err("The SSH repository URL needs a host and a repository path".into());
        }
        let username = url_user
            .filter(|u| !u.is_empty())
            .or_else(|| username_override.filter(|u| !u.is_empty()))
            .unwrap_or("git")
            .to_owned();
        return Ok(RemoteTarget::Ssh(SshTarget {
            username,
            host: host.to_ascii_lowercase(),
            port: 22,
            repo_path,
        }));
    }
    Err("The repository URL must use https://, ssh://, or git@host:path".into())
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl Config {
    /// Checks the configuration and normalizes the folder.
    pub fn validated(mut self) -> Result<Self, String> {
        self.url = self.url.trim().trim_end_matches('/').to_owned();
        let _ = parse_remote_target(&self.url, self.username.as_deref())?;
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
        self.host_key_fingerprint = self
            .host_key_fingerprint
            .map(|fp| fp.trim().to_owned())
            .filter(|fp| !fp.is_empty());
        self.included_folders = self
            .included_folders
            .into_iter()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        self.included_documents = self.included_documents.map(|docs| {
            docs.into_iter()
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty())
                .collect()
        });
        if !self.included_folders.is_empty() && self.included_documents.is_none() {
            self.included_documents = Some(BTreeSet::new());
        }
        Ok(self)
    }

    /// Whether synchronization is restricted to a selected subset of workspace
    /// folders and documents (as opposed to the entire workspace).
    pub fn is_selective(&self) -> bool {
        self.included_documents.is_some() || !self.included_folders.is_empty()
    }

    /// Returns whether a Markdown document with `document_id` and direct folder
    /// `parent_id` is within this configuration's synchronization scope.
    pub fn includes_document(
        &self,
        document_id: &str,
        parent_id: Option<&str>,
        folder_parents: &BTreeMap<String, Option<String>>,
    ) -> bool {
        if !self.is_selective() {
            return true;
        }
        if self
            .included_documents
            .as_ref()
            .is_some_and(|docs| docs.contains(document_id))
        {
            return true;
        }
        let mut current = parent_id;
        let mut depth = 0usize;
        while let Some(folder_id) = current {
            if self.included_folders.contains(folder_id) {
                return true;
            }
            depth += 1;
            if depth > 64 {
                break;
            }
            current = folder_parents.get(folder_id).and_then(Option::as_deref);
        }
        false
    }

    /// Parses the validated repository URL into an HTTPS or SSH target.
    pub fn target(&self) -> Result<RemoteTarget, String> {
        parse_remote_target(&self.url, self.username.as_deref())
    }

    /// Whether this configuration uses SSH transport.
    pub fn is_ssh(&self) -> bool {
        matches!(self.target(), Ok(RemoteTarget::Ssh(_)))
    }

    /// The origin to grant as `network:{origin}` (`https://...` or `ssh://...`).
    pub fn origin(&self) -> String {
        match self.target() {
            Ok(RemoteTarget::Ssh(ssh)) => {
                if ssh.port == 22 {
                    format!("ssh://{}", ssh.host)
                } else {
                    format!("ssh://{}:{}", ssh.host, ssh.port)
                }
            }
            _ => {
                let rest = self.url.strip_prefix("https://").unwrap_or(&self.url);
                format!(
                    "https://{}",
                    rest.split('/').next().unwrap_or("").to_ascii_lowercase()
                )
            }
        }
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

/// One entry in the recent commit history shown in the Git panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub commit: String,
    pub subject: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub time: i64,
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
    /// When synchronization last ran (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<i64>,
    /// Document files by path inside the folder.
    #[serde(default)]
    pub files: BTreeMap<String, FileState>,
    /// Documents whose files were deleted in the repository, which are no
    /// longer exported.
    #[serde(default)]
    pub excluded: BTreeSet<String>,
    /// Recent commit history (most recent first, capped at 15).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
}

/// The workspace's plugin data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Config>,
    #[serde(default)]
    pub state: State,
}

/// The name under which a workspace's secret (PAT or SSH private key) is
/// stored with `credentials.set`.
pub fn credential_name(workspace: &str) -> String {
    format!("workspace:{workspace}")
}

/// The name under which a workspace's generated SSH public key (and
/// fingerprint) is kept on this device so the user can copy it to GitHub/GitLab.
pub fn ssh_pubkey_credential_name(workspace: &str) -> String {
    format!("workspace:{workspace}:ssh_pub")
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
            host_key_fingerprint: None,
            ..Config::default()
        }
        .validated()
        .unwrap();
        assert_eq!(config.url, "https://example.com/team/notes.git");
        assert_eq!(config.folder, "docs/notes");
        assert_eq!(config.username, None);
        assert_eq!(config.origin(), "https://example.com");
        assert!(!config.is_ssh());

        let ssh_scp = Config {
            url: "git@github.com:org/notes.git".into(),
            branch: "main".into(),
            ..Config::default()
        }
        .validated()
        .unwrap();
        assert!(ssh_scp.is_ssh());
        assert_eq!(ssh_scp.origin(), "ssh://github.com");
        assert_eq!(
            ssh_scp.target().unwrap(),
            RemoteTarget::Ssh(SshTarget {
                username: "git".into(),
                host: "github.com".into(),
                port: 22,
                repo_path: "org/notes.git".into(),
            })
        );

        let ssh_uri = Config {
            url: "ssh://git@git.example.com:2222/team/notes.git".into(),
            branch: "main".into(),
            ..Config::default()
        }
        .validated()
        .unwrap();
        assert!(ssh_uri.is_ssh());
        assert_eq!(ssh_uri.origin(), "ssh://git.example.com:2222");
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

    #[test]
    fn selective_scope_matches_documents_and_nested_folders_and_defaults_to_all() {
        let legacy: Config = serde_json::from_str(
            r#"{"url":"https://example.com/org/repo.git","branch":"main","folder":""}"#,
        )
        .unwrap();
        assert!(!legacy.is_selective());
        let parents = BTreeMap::from([
            ("ws.f1".to_owned(), None),
            ("ws.f2".to_owned(), Some("ws.f1".to_owned())),
            ("ws.other".to_owned(), None),
        ]);
        assert!(legacy.includes_document("ws.d1", None, &parents));

        let selective = Config {
            url: "https://example.com/org/repo.git".into(),
            branch: "main".into(),
            included_documents: Some(BTreeSet::from(["ws.d_root".to_owned()])),
            included_folders: BTreeSet::from(["ws.f1".to_owned()]),
            ..Config::default()
        }
        .validated()
        .unwrap();
        assert!(selective.is_selective());
        assert!(selective.includes_document("ws.d_root", None, &parents));
        assert!(selective.includes_document("ws.d_in_f1", Some("ws.f1"), &parents));
        assert!(selective.includes_document("ws.d_in_f2", Some("ws.f2"), &parents));
        assert!(!selective.includes_document("ws.d_other", Some("ws.other"), &parents));
        assert!(!selective.includes_document("ws.d_unselected", None, &parents));

        // Folder-only config normalizes `included_documents` to `Some({})`.
        let folder_only = Config {
            url: "https://example.com/org/repo.git".into(),
            branch: "main".into(),
            included_folders: BTreeSet::from(["ws.f1".to_owned()]),
            ..Config::default()
        }
        .validated()
        .unwrap();
        assert!(folder_only.is_selective());
        assert_eq!(folder_only.included_documents, Some(BTreeSet::new()));
        assert!(folder_only.includes_document("ws.d_in_f1", Some("ws.f1"), &parents));
        assert!(!folder_only.includes_document("ws.d_root", None, &parents));
    }
}
