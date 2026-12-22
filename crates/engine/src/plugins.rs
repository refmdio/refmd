//! What the engine keeps for plugins (docs/plugins.md, sections 3, 6.8, and
//! 8): their data in documents and in each workspace's plugin data resource,
//! which is encrypted and synchronized like a document, their secrets on
//! this device, and the device's plugin settings.

use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::{OptionalExtension, params};

use crate::document::{self, KIND_PLUGIN_DATA};
use crate::{Engine, Error, secrets};

/// Where plugin data is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataPlace {
    /// The plugin data resource of the workspace.
    Workspace,
    /// A document, or a document of the plugin's own type.
    Document(Id),
}

fn secret_name(plugin: &str, name: &str) -> String {
    format!("plugin.{plugin}.{name}")
}

impl Engine {
    /// The plugin data resource of a plugin in a workspace. Two devices may
    /// create one at the same time; every device then uses the one with the
    /// lowest identifier.
    fn plugin_data_resource(&self, workspace: Id, plugin: &str) -> Result<Option<Id>, Error> {
        let resource: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT resource FROM documents WHERE workspace = ?1 AND kind = ?2 AND title = ?3
                 ORDER BY resource LIMIT 1",
                params![workspace.0.to_vec(), KIND_PLUGIN_DATA, plugin],
                |row| row.get(0),
            )
            .optional()?;
        Ok(resource.and_then(|bytes| bytes.try_into().ok()).map(Id))
    }

    /// A plugin's data in a place, as JSON text.
    pub fn plugin_data(
        &self,
        workspace: Id,
        place: DataPlace,
        plugin: &str,
    ) -> Result<Option<String>, Error> {
        let resource = match place {
            DataPlace::Document(resource) => resource,
            DataPlace::Workspace => match self.plugin_data_resource(workspace, plugin)? {
                Some(resource) => resource,
                None => return Ok(None),
            },
        };
        let ws_bytes = workspace.0.to_vec();
        let res_bytes = resource.0.to_vec();
        let cached: Option<Option<String>> = self
            .store()
            .connection()
            .prepare_cached(
                "SELECT value FROM plugin_data_cache
                 WHERE workspace = ?1 AND resource = ?2 AND plugin = ?3",
            )?
            .query_row(params![ws_bytes, res_bytes, plugin], |row| row.get(0))
            .optional()?;
        if let Some(value) = cached {
            return Ok(value);
        }
        let (_, certificate, _, _) = self.identity()?;
        let value = document::load(self.store().connection(), workspace, resource, &certificate)?
            .plugin_data(plugin);
        let _ = self
            .store()
            .connection()
            .prepare_cached(
                "INSERT OR REPLACE INTO plugin_data_cache (workspace, resource, plugin, value)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .and_then(|mut stmt| stmt.execute(params![ws_bytes, res_bytes, plugin, value]));
        Ok(value)
    }

    /// Replaces a plugin's data in a place, or removes it, as a change of the
    /// resource that holds it.
    pub fn set_plugin_data(
        &mut self,
        workspace: Id,
        place: DataPlace,
        plugin: &str,
        value: Option<&str>,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.plugin_data(workspace, place, plugin)?.as_deref() == value {
            return Ok(());
        }
        let resource = match place {
            DataPlace::Document(resource) => resource,
            DataPlace::Workspace => match self.plugin_data_resource(workspace, plugin)? {
                Some(resource) => resource,
                None => self.create_document(workspace, plugin, KIND_PLUGIN_DATA, None, created)?,
            },
        };
        self.edit_document(workspace, resource, created, |document| {
            document.set_plugin_data(plugin, value)
        })
    }

    /// Compacts any `KIND_PLUGIN_DATA` resources in `workspace` that still hold
    /// full-history Loro snapshots, uncompacted `document_updates`, or lack a
    /// `plugin_data_cache` row. Runs outside plugin execution budgets so opening
    /// a plugin settings view hits `plugin_data_cache` in O(1).
    pub fn compact_plugin_data_for_workspace(&mut self, workspace: Id) -> Result<usize, Error> {
        let Ok((_, certificate, _, _)) = self.identity() else {
            return Ok(0);
        };
        let ws_bytes = workspace.0.to_vec();
        let candidates: Vec<(Id, Option<Vec<u8>>, i64, i64)> = {
            let mut stmt = self.store().connection().prepare_cached(
                "SELECT d.resource,
                        ds.state,
                        (SELECT COUNT(1) FROM document_updates du
                         WHERE du.workspace = d.workspace AND du.resource = d.resource),
                        (SELECT COUNT(1) FROM plugin_data_cache pc
                         WHERE pc.workspace = d.workspace AND pc.resource = d.resource)
                 FROM documents d
                 LEFT JOIN document_states ds
                   ON ds.workspace = d.workspace AND ds.resource = d.resource
                 WHERE d.workspace = ?1 AND d.kind = ?2",
            )?;
            let rows = stmt.query_map(params![&ws_bytes, KIND_PLUGIN_DATA], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Option<Vec<u8>>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (res_bytes, state, update_count, cache_count) = row?;
                if let Ok(res_arr) = <[u8; 16]>::try_from(res_bytes.as_slice()) {
                    out.push((Id(res_arr), state, update_count, cache_count));
                }
            }
            out
        };

        let mut compacted = 0usize;
        for (resource, state, update_count, cache_count) in candidates {
            let Some(state_bytes) = state else {
                continue;
            };
            let already_shallow = loro::LoroDoc::decode_import_blob_meta(&state_bytes, false)
                .is_ok_and(|meta| matches!(meta.mode, loro::EncodedBlobMode::ShallowSnapshot));
            if already_shallow && update_count == 0 && cache_count > 0 {
                continue;
            }
            let conn = self.store().connection();
            let doc = document::load(conn, workspace, resource, &certificate)?;
            let shallow = doc.snapshot()?;
            let all_data = doc.all_plugin_data();
            let res_bytes = resource.0.to_vec();
            conn.execute_batch("SAVEPOINT compact_plugin_data")?;
            let res: Result<(), Error> = (|| {
                conn.prepare_cached(
                    "UPDATE document_states SET state = ?3
                     WHERE workspace = ?1 AND resource = ?2",
                )?
                .execute(params![&ws_bytes, &res_bytes, &shallow])?;
                conn.prepare_cached(
                    "DELETE FROM document_updates WHERE workspace = ?1 AND resource = ?2",
                )?
                .execute(params![&ws_bytes, &res_bytes])?;
                conn.prepare_cached(
                    "DELETE FROM plugin_data_cache WHERE workspace = ?1 AND resource = ?2",
                )?
                .execute(params![&ws_bytes, &res_bytes])?;
                for (plugin, value) in all_data {
                    conn.prepare_cached(
                        "INSERT INTO plugin_data_cache (workspace, resource, plugin, value)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![&ws_bytes, &res_bytes, plugin, value])?;
                }
                Ok(())
            })();
            match res {
                Ok(()) => conn.execute_batch("RELEASE SAVEPOINT compact_plugin_data")?,
                Err(err) => {
                    let _ = conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT compact_plugin_data; RELEASE SAVEPOINT compact_plugin_data",
                    );
                    return Err(err);
                }
            }
            compacted += 1;
        }
        Ok(compacted)
    }

    /// A plugin's secret on this device.
    pub fn plugin_secret(&self, plugin: &str, name: &str) -> Result<Option<String>, Error> {
        let value = secrets::get(self.store().connection(), &secret_name(plugin, name))?;
        Ok(value.map(|value| String::from_utf8_lossy(&value).into_owned()))
    }

    /// Stores a plugin's secret on this device, or deletes it.
    pub fn set_plugin_secret(
        &self,
        plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), Error> {
        let key = secret_name(plugin, name);
        match value {
            Some(value) => secrets::put(self.store().connection(), &key, value.as_bytes())?,
            None => {
                self.store()
                    .connection()
                    .execute("DELETE FROM secrets WHERE name = ?1", [key])?;
            }
        }
        Ok(())
    }

    /// All secrets a plugin kept on this device, keyed by secret name without
    /// the `plugin.<plugin>.` prefix.
    pub(crate) fn plugin_secrets(
        &self,
        plugin: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        let prefix = format!("plugin.{plugin}.");
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name, value FROM secrets WHERE substr(name, 1, length(?1)) = ?1")?;
        let rows = statement
            .query_map([&prefix], |row| {
                let name: String = row.get(0)?;
                let value: Vec<u8> = row.get(1)?;
                Ok((name, value))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = std::collections::BTreeMap::new();
        for (full_name, value) in rows {
            if let Some(short) = full_name.strip_prefix(&prefix) {
                out.insert(
                    short.to_owned(),
                    String::from_utf8_lossy(&value).into_owned(),
                );
            }
        }
        Ok(out)
    }

    /// Deletes every secret a plugin kept on this device.
    pub fn delete_plugin_secrets(&self, plugin: &str) -> Result<(), Error> {
        let prefix = format!("plugin.{plugin}.");
        self.store().connection().execute(
            "DELETE FROM secrets WHERE substr(name, 1, length(?1)) = ?1",
            [prefix],
        )?;
        Ok(())
    }

    /// A device setting, such as the installed plugins and their grants.
    pub fn device_setting(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Changes a device setting, or removes it.
    pub fn set_device_setting(&self, name: &str, value: Option<&[u8]>) -> Result<(), Error> {
        let connection = self.store().connection();
        match value {
            Some(value) => connection.execute(
                "INSERT INTO settings (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                params![name, value],
            )?,
            None => connection.execute("DELETE FROM settings WHERE name = ?1", [name])?,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::DataPlace;
    use crate::Engine;
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn plugins_keep_data_secrets_and_settings() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Notes", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let plan = alice
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        server.sync(&mut alice).unwrap();

        let git = "org.refmd.git";
        assert_eq!(
            alice
                .plugin_data(workspace, DataPlace::Workspace, git)
                .unwrap(),
            None
        );
        alice
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                git,
                Some(r#"{"url":"x"}"#),
                4,
            )
            .unwrap();
        alice
            .set_plugin_data(workspace, DataPlace::Document(plan), git, Some("1"), 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        // The plugin data resource stays out of the folder tree and search.
        assert_eq!(alice.documents(workspace).unwrap().len(), 1);
        assert!(alice.search(git).unwrap().is_empty());

        // Another device of the account reads the shared data.
        let mut laptop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        laptop.prepare_device(created.account).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .restore_with_recovery_key(&created.recovery_key, 5)
            .unwrap();
        server.sync(&mut laptop).unwrap();
        server.sync(&mut laptop).unwrap();
        assert_eq!(
            laptop
                .plugin_data(workspace, DataPlace::Workspace, git)
                .unwrap()
                .as_deref(),
            Some(r#"{"url":"x"}"#)
        );
        assert_eq!(
            laptop
                .plugin_data(workspace, DataPlace::Document(plan), git)
                .unwrap()
                .as_deref(),
            Some("1")
        );
        laptop
            .set_plugin_data(workspace, DataPlace::Workspace, git, None, 6)
            .unwrap();
        assert_eq!(
            laptop
                .plugin_data(workspace, DataPlace::Workspace, git)
                .unwrap(),
            None
        );

        // Secrets and settings stay on the device.
        alice
            .set_plugin_secret(git, "workspace:x", Some("token"))
            .unwrap();
        assert_eq!(
            alice.plugin_secret(git, "workspace:x").unwrap().as_deref(),
            Some("token")
        );
        assert_eq!(laptop.plugin_secret(git, "workspace:x").unwrap(), None);
        alice.set_plugin_secret(git, "workspace:x", None).unwrap();
        assert_eq!(alice.plugin_secret(git, "workspace:x").unwrap(), None);
        // Uninstalling deletes all of a plugin's secrets, and no other's.
        alice.set_plugin_secret(git, "a", Some("1")).unwrap();
        alice.set_plugin_secret(git, "b", Some("2")).unwrap();
        alice
            .set_plugin_secret("org.refmd.gitx", "a", Some("3"))
            .unwrap();
        alice.delete_plugin_secrets(git).unwrap();
        assert_eq!(alice.plugin_secret(git, "a").unwrap(), None);
        assert_eq!(alice.plugin_secret(git, "b").unwrap(), None);
        assert_eq!(
            alice
                .plugin_secret("org.refmd.gitx", "a")
                .unwrap()
                .as_deref(),
            Some("3")
        );
        alice.set_device_setting("plugins", Some(b"{}")).unwrap();
        assert_eq!(
            alice.device_setting("plugins").unwrap().as_deref(),
            Some(&b"{}"[..])
        );
        alice.set_device_setting("plugins", None).unwrap();
        assert_eq!(alice.device_setting("plugins").unwrap(), None);
    }

    #[test]
    fn plugin_data_uses_shallow_snapshot_so_repeated_overwrites_stay_bounded_and_sync() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Notes", 2).unwrap();
        server.sync(&mut alice).unwrap();

        let plugin = "me.munenick.outline";
        // Simulate 40 checkpoint overwrites of a ~20 KiB JSON payload.
        let mut last_payload = String::new();
        for i in 0..40u64 {
            last_payload = format!(r#"{{"rev":{i},"pad":"{}"}}"#, "x".repeat(20_000));
            alice
                .set_plugin_data(
                    workspace,
                    DataPlace::Workspace,
                    plugin,
                    Some(&last_payload),
                    10 + i,
                )
                .unwrap();
        }
        server.sync(&mut alice).unwrap();

        // Stored Loro state for KIND_PLUGIN_DATA must stay bounded (shallow snapshot),
        // nowhere near 40 * 20 KiB = 800 KiB.
        let state_len: i64 = alice
            .store()
            .connection()
            .query_row(
                "SELECT length(ds.state) FROM document_states ds
                 JOIN documents d ON d.workspace = ds.workspace AND d.resource = ds.resource
                 WHERE d.workspace = ?1 AND d.kind = ?2",
                rusqlite::params![workspace.0.to_vec(), crate::document::KIND_PLUGIN_DATA],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            state_len < 60_000,
            "expected shallow snapshot < 60 KiB after 40x20 KiB overwrites, got {state_len} bytes"
        );
        assert_eq!(
            alice
                .plugin_data(workspace, DataPlace::Workspace, plugin)
                .unwrap()
                .as_deref(),
            Some(last_payload.as_str())
        );

        // Second device syncs and reads the exact latest payload cleanly.
        let mut laptop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        laptop.prepare_device(created.account).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .restore_with_recovery_key(&created.recovery_key, 100)
            .unwrap();
        server.sync(&mut laptop).unwrap();
        assert_eq!(
            laptop
                .plugin_data(workspace, DataPlace::Workspace, plugin)
                .unwrap()
                .as_deref(),
            Some(last_payload.as_str())
        );

        // Compaction is a no-op once shallow snapshot and cache are already in place.
        assert_eq!(
            alice.compact_plugin_data_for_workspace(workspace).unwrap(),
            0
        );
        // Clearing cache causes compaction to warm it back up once.
        alice
            .store()
            .connection()
            .execute("DELETE FROM plugin_data_cache", [])
            .unwrap();
        assert_eq!(
            alice.compact_plugin_data_for_workspace(workspace).unwrap(),
            1
        );
        assert_eq!(
            alice.compact_plugin_data_for_workspace(workspace).unwrap(),
            0
        );
    }
}
