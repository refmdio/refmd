//! Where a device keeps its databases, and which server accounts it holds.

use std::path::{Path, PathBuf};

use refmd_protocol::wire::Id;
use sha2::{Digest, Sha256};

use super::auth::{Server, decode_id, encode_id};

/// The data directory of the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    root: PathBuf,
}

/// A server account held on this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// The server's address, such as `https://refmd.example`.
    pub server: String,
    pub account: Id,
}

impl Paths {
    /// The platform's local application data directory, such as
    /// `~/.local/share/RefMD` on Linux.
    pub fn platform() -> Option<Self> {
        dirs::data_local_dir().map(|directory| Self::at(directory.join("RefMD")))
    }

    /// A data directory at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of the databases of one server.
    pub fn server_directory(&self, server: &Server) -> PathBuf {
        self.root.join("servers").join(server_slug(server))
    }

    /// The database of an account on a server.
    pub fn database(&self, server: &Server, account: &Id) -> PathBuf {
        self.server_directory(server)
            .join(format!("{}.db", encode_id(account)))
    }

    /// Account-scoped device-local data (appearance record and installed theme
    /// packages), isolated from every other account on this device.
    pub fn account_directory(&self, server: &Server, account: &Id) -> PathBuf {
        self.root
            .join("accounts")
            .join(server_slug(server))
            .join(encode_id(account))
    }

    /// The directory of database keys kept in files, where the platform has
    /// no credential store.
    pub fn key_directory(&self) -> PathBuf {
        self.root.join("keys")
    }

    /// The name of the database key of an account on a server.
    pub fn key_name(server: &Server, account: &Id) -> String {
        format!("{}.{}", server_slug(server), encode_id(account))
    }

    fn profiles_file(&self) -> PathBuf {
        self.root.join("profiles.json")
    }

    /// The server accounts held on this device, most recently used first.
    pub fn profiles(&self) -> Vec<Profile> {
        self.read_profile_entries()
            .into_iter()
            .map(|(profile, _)| profile)
            .collect()
    }

    /// The human-readable label (display name and/or email) saved for `profile`,
    /// if known on this device.
    pub fn profile_label(&self, profile: &Profile) -> Option<String> {
        self.read_profile_entries()
            .into_iter()
            .find(|(existing, _)| existing == profile)
            .and_then(|(_, label)| label)
    }

    /// Updates the human-readable label for `profile` without changing its
    /// recency order.
    pub fn set_profile_label(&self, profile: &Profile, label: &str) -> std::io::Result<()> {
        let trimmed = label.trim();
        let label = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        let mut entries = self.read_profile_entries();
        if let Some((_, existing_label)) = entries.iter_mut().find(|(p, _)| p == profile) {
            *existing_label = label;
            self.write_profile_entries(&entries)
        } else {
            Ok(())
        }
    }

    /// Records `profile` as the most recently used, preserving any saved label.
    pub fn remember(&self, profile: &Profile) -> std::io::Result<()> {
        let mut entries = self.read_profile_entries();
        let existing_label = entries
            .iter()
            .find(|(existing, _)| existing == profile)
            .and_then(|(_, label)| label.clone());
        entries.retain(|(existing, _)| existing != profile);
        entries.insert(0, (profile.clone(), existing_label));
        self.write_profile_entries(&entries)
    }

    /// Forgets `profile`.
    pub fn forget(&self, profile: &Profile) -> std::io::Result<()> {
        let mut entries = self.read_profile_entries();
        entries.retain(|(existing, _)| existing != profile);
        self.write_profile_entries(&entries)
    }

    fn read_profile_entries(&self) -> Vec<(Profile, Option<String>)> {
        let Ok(text) = std::fs::read_to_string(self.profiles_file()) else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return Vec::new();
        };
        value["profiles"]
            .as_array()
            .map(|profiles| {
                profiles
                    .iter()
                    .filter_map(|profile| {
                        let item = Profile {
                            server: profile["server"].as_str()?.to_owned(),
                            account: decode_id(profile["account"].as_str()?)?,
                        };
                        let label = profile["label"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        Some((item, label))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn write_profile_entries(&self, entries: &[(Profile, Option<String>)]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let list: Vec<serde_json::Value> = entries
            .iter()
            .map(|(profile, label)| {
                let mut obj = serde_json::json!({
                    "server": profile.server,
                    "account": encode_id(&profile.account),
                });
                if let Some(label) = label {
                    obj["label"] = serde_json::Value::String(label.clone());
                }
                obj
            })
            .collect();
        let text = serde_json::to_string_pretty(&serde_json::json!({ "profiles": list }))
            .expect("profiles");
        let temporary = self.profiles_file().with_extension("tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(temporary, self.profiles_file())
    }
}

/// A file name for a server: its host and a hash of its address.
fn server_slug(server: &Server) -> String {
    let host: String = server
        .url()
        .host_str()
        .unwrap_or("server")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let digest = Sha256::digest(server.origin().as_bytes());
    let suffix: String = digest[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{host}-{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_servers_and_remembers_profiles() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::at(directory.path());
        let one = Server::parse("refmd.example").unwrap();
        let two = Server::parse("http://localhost:4000").unwrap();
        assert_ne!(paths.server_directory(&one), paths.server_directory(&two));
        assert!(
            paths
                .database(&one, &Id([1; 16]))
                .starts_with(paths.server_directory(&one))
        );
        let name = Paths::key_name(&two, &Id([1; 16]));
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        );

        assert!(paths.profiles().is_empty());
        let first = Profile {
            server: one.origin(),
            account: Id([1; 16]),
        };
        let second = Profile {
            server: two.origin(),
            account: Id([2; 16]),
        };
        paths.remember(&first).unwrap();
        paths.remember(&second).unwrap();
        paths.remember(&first).unwrap();
        assert_eq!(paths.profiles(), vec![first.clone(), second.clone()]);
        paths.forget(&first).unwrap();
        assert_eq!(paths.profiles(), vec![second]);
    }
}
