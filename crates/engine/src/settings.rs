//! Workspace settings: the name and the retention periods, which the
//! server bounds (sync, section 2.2).

#[cfg(test)]
use refmd_protocol::authorization::RecommendedPlugin;
use refmd_protocol::authorization::{EncryptedMetadata, PrivateSettings, WorkspaceSettings};
use refmd_protocol::keys::{WorkspaceEpoch, workspace_metadata_key};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::ops::encrypt;
use refmd_protocol::wire::{Id, Timestamp, decode, encode};
use rusqlite::params;

use crate::{Engine, Error, Intent, counters};

/// The range of a retention period in days, and its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayBounds {
    pub min: u32,
    pub max: u32,
    pub default: u32,
}

impl DayBounds {
    pub fn contains(&self, days: u32) -> bool {
        (self.min..=self.max).contains(&days)
    }
}

/// The retention periods a server accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub trash_days: DayBounds,
    pub history_days: DayBounds,
}

impl Default for Retention {
    /// The defaults of the specification, until the server says otherwise.
    fn default() -> Self {
        Self {
            trash_days: DayBounds {
                min: 1,
                max: 365,
                default: 30,
            },
            history_days: DayBounds {
                min: 1,
                max: 3650,
                default: 365,
            },
        }
    }
}

/// A workspace's settings as members see them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSettingsSummary {
    pub name: String,
    pub trash_days: u32,
    pub history_days: u32,
}

const RETENTION: &str = "server.retention";

fn pending_name(workspace: Id) -> String {
    let hex: String = workspace
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("settings.{hex}")
}

/// Device setting storing the server's maximum single attachment size in bytes.
const ATTACHMENT_LIMIT: &str = "server.attachment_bytes";

impl Engine {
    /// Remembers the maximum single attachment size reported by the server.
    pub fn set_max_attachment_bytes(&self, bytes: u64) -> Result<(), Error> {
        let clamped = bytes.max(refmd_protocol::content::CHUNK_SIZE as u64);
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![ATTACHMENT_LIMIT, clamped.to_be_bytes().as_slice()],
        )?;
        Ok(())
    }

    /// The maximum single attachment size accepted by the server, in bytes.
    pub fn max_attachment_bytes(&self) -> usize {
        let bytes: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [ATTACHMENT_LIMIT],
                |row| row.get(0),
            )
            .ok();
        let Some(bytes) = bytes.filter(|b| b.len() == 8) else {
            return crate::attachments::MAX_ATTACHMENT;
        };
        let value = u64::from_be_bytes(bytes.try_into().expect("eight bytes"));
        usize::try_from(value)
            .unwrap_or(crate::attachments::MAX_ATTACHMENT)
            .max(refmd_protocol::content::CHUNK_SIZE)
    }

    /// The maximum number of 1 MiB chunks permitted for one attachment.
    pub fn max_attachment_chunks(&self) -> u32 {
        self.max_attachment_bytes()
            .div_ceil(refmd_protocol::content::CHUNK_SIZE)
            .max(1) as u32
    }

    /// Remembers the retention periods the server accepts.
    pub fn set_retention(&self, retention: &Retention) -> Result<(), Error> {
        let values = [
            retention.trash_days.min,
            retention.trash_days.max,
            retention.trash_days.default,
            retention.history_days.min,
            retention.history_days.max,
            retention.history_days.default,
        ];
        let bytes: Vec<u8> = values
            .iter()
            .flat_map(|value| value.to_be_bytes())
            .collect();
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![RETENTION, bytes],
        )?;
        Ok(())
    }

    /// The retention periods the server accepts, as last reported.
    pub fn retention(&self) -> Retention {
        let bytes: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [RETENTION],
                |row| row.get(0),
            )
            .ok();
        let Some(bytes) = bytes.filter(|bytes| bytes.len() == 24) else {
            return Retention::default();
        };
        let value = |index: usize| {
            u32::from_be_bytes(
                bytes[index * 4..index * 4 + 4]
                    .try_into()
                    .expect("four bytes"),
            )
        };
        Retention {
            trash_days: DayBounds {
                min: value(0),
                max: value(1),
                default: value(2),
            },
            history_days: DayBounds {
                min: value(3),
                max: value(4),
                default: value(5),
            },
        }
    }

    /// A workspace's current settings.
    pub fn workspace_settings(&self, workspace: Id) -> Option<WorkspaceSettingsSummary> {
        let view = self.workspace(&workspace)?;
        let settings = view.log().current().settings();
        Some(WorkspaceSettingsSummary {
            name: self.workspace_name(workspace).unwrap_or_default(),
            trash_days: settings.trash_retention_days,
            history_days: settings.history_retention_days,
        })
    }

    /// Changes a workspace's name and retention periods, within the periods
    /// the server accepts.
    pub fn change_workspace_settings(
        &mut self,
        workspace: Id,
        settings: &WorkspaceSettingsSummary,
        created: Timestamp,
    ) -> Result<(), Error> {
        let retention = self.retention();
        if !retention.trash_days.contains(settings.trash_days)
            || !retention.history_days.contains(settings.history_days)
        {
            return Err(Error::Refused("retention outside the server's limits"));
        }
        let name = settings.name.trim();
        if name.is_empty() {
            return Err(Error::Refused("empty name"));
        }
        let recommended = self.recommended_plugins(workspace);
        self.store_settings_change(
            workspace,
            settings.trash_days,
            settings.history_days,
            &PrivateSettings {
                name: name.as_bytes().to_vec(),
                recommended_plugins: recommended,
            },
        )?;
        self.change_members(workspace, Intent::ChangeSettings, created)
    }

    /// Replaces the plugins a workspace recommends to its members (F-EXT-6),
    /// keeping its name and retention periods.
    #[cfg(test)]
    pub fn set_recommended_plugins(
        &mut self,
        workspace: Id,
        plugins: Vec<RecommendedPlugin>,
        created: Timestamp,
    ) -> Result<(), Error> {
        let current = self
            .workspace_settings(workspace)
            .ok_or(Error::NoWorkspace)?;
        let mut seen = std::collections::BTreeSet::new();
        if plugins.iter().any(|plugin| {
            plugin.id.is_empty() || plugin.url.is_empty() || !seen.insert(plugin.id.clone())
        }) {
            return Err(Error::Refused("invalid recommendation"));
        }
        self.store_settings_change(
            workspace,
            current.trash_days,
            current.history_days,
            &PrivateSettings {
                name: current.name.into_bytes(),
                recommended_plugins: plugins,
            },
        )?;
        self.change_members(workspace, Intent::ChangeSettings, created)
    }

    /// Stores the settings a queued change sets, so that it can be built
    /// again after a conflict.
    fn store_settings_change(
        &self,
        workspace: Id,
        trash_days: u32,
        history_days: u32,
        private: &PrivateSettings,
    ) -> Result<(), Error> {
        let mut stored = trash_days.to_be_bytes().to_vec();
        stored.extend_from_slice(&history_days.to_be_bytes());
        stored.extend_from_slice(&encode(private));
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![pending_name(workspace), stored],
        )?;
        Ok(())
    }

    /// The settings operation of the change this device stored, encrypted
    /// for the latest epoch.
    pub(crate) fn settings_operation(&self, workspace: Id) -> Result<WorkspaceSettings, Error> {
        let stored: Vec<u8> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [pending_name(workspace)],
                |row| row.get(0),
            )
            .map_err(|_| Error::Refused("no settings change"))?;
        if stored.len() < 8 {
            return Err(Error::Refused("no settings change"));
        }
        let trash = u32::from_be_bytes(stored[0..4].try_into().expect("four bytes"));
        let history = u32::from_be_bytes(stored[4..8].try_into().expect("four bytes"));
        let private = decode::<PrivateSettings>(&stored[8..])?;
        Ok(WorkspaceSettings {
            trash_retention_days: trash,
            history_retention_days: history,
            private_settings: self.encrypt_workspace_metadata(workspace, &encode(&private))?,
        })
    }

    /// Encrypts workspace metadata under the metadata key of the latest
    /// epoch, as this device.
    pub(crate) fn encrypt_workspace_metadata(
        &self,
        workspace: Id,
        plaintext: &[u8],
    ) -> Result<EncryptedMetadata, Error> {
        let (_, certificate, _, _) = self.identity()?;
        let epoch = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .log()
            .current()
            .epoch();
        let key = self
            .workspace_key(workspace, epoch)?
            .ok_or(Error::NoWorkspace)?;
        let context = WorkspaceEpoch { workspace, epoch };
        let metadata_key = workspace_metadata_key(&key, &context)?;
        let mut base = b"workspace-metadata:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&epoch.to_be_bytes());
        let generation = counters::reserve(
            self.store().connection(),
            &base,
            aead::WORKSPACE_METADATA.as_str(),
            1,
        )?;
        Ok(EncryptedMetadata {
            epoch,
            ciphertext: encrypt(
                metadata_key.as_slice(),
                aead::WORKSPACE_METADATA,
                &context,
                plaintext,
                &certificate,
                generation,
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn workspaces_use_the_servers_retention_and_change_settings_within_it() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let retention = Retention {
            trash_days: DayBounds {
                min: 7,
                max: 90,
                default: 14,
            },
            history_days: DayBounds {
                min: 30,
                max: 730,
                default: 180,
            },
        };
        alice.set_retention(&retention).unwrap();
        assert_eq!(alice.retention(), retention);
        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let settings = alice.workspace_settings(workspace).unwrap();
        assert_eq!((settings.trash_days, settings.history_days), (14, 180));

        let changed = WorkspaceSettingsSummary {
            name: "Team notes".into(),
            trash_days: 60,
            history_days: 365,
        };
        assert!(matches!(
            alice.change_workspace_settings(
                workspace,
                &WorkspaceSettingsSummary {
                    trash_days: 365,
                    ..changed.clone()
                },
                3
            ),
            Err(Error::Refused(_))
        ));
        alice
            .change_workspace_settings(workspace, &changed, 3)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.workspace_settings(workspace).unwrap(), changed);
        assert_eq!(
            alice.workspaces().unwrap()[0].name.as_deref(),
            Some("Team notes")
        );

        // Recommended plugins, kept by later changes of the name.
        let board = RecommendedPlugin {
            id: b"org.example.board".to_vec(),
            url: b"https://example.com/board.wasm".to_vec(),
            module: refmd_protocol::wire::Hash([7; 48]),
        };
        assert!(matches!(
            alice.set_recommended_plugins(workspace, vec![board.clone(), board.clone()], 4),
            Err(Error::Refused(_))
        ));
        alice
            .set_recommended_plugins(workspace, vec![board.clone()], 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.recommended_plugins(workspace), vec![board.clone()]);
        alice
            .change_workspace_settings(
                workspace,
                &WorkspaceSettingsSummary {
                    name: "Team".into(),
                    ..changed
                },
                5,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.recommended_plugins(workspace), vec![board]);
        assert_eq!(alice.workspace_settings(workspace).unwrap().name, "Team");
    }
}
