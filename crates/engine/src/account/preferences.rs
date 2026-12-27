//! End-to-end encrypted synchronization of personal UI preferences across an
//! account's full devices.
//!
//! Only keys listed in [`is_synced_ui_setting`] are encrypted and submitted to
//! the account scope; device-specific layout and zoom settings remain local.

use std::collections::BTreeMap;

use refmd_protocol::account::{
    AccountPreferences, PreferenceEntry, PreferencesPayload, open_account_preferences,
    seal_account_preferences, verify_account_preferences,
};
use refmd_protocol::suite::SignatureSuite;
use refmd_protocol::suite::signature::SigningKey;
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, decode};

use crate::counters;
use crate::engine::Engine;
use crate::outbox;
use crate::secrets::{self, name};
use crate::{Error, Scope};

pub use refmd_model::MAX_SYNCED_THEME_BYTES;

/// Maximum serialized length of a base64-encoded synced `.refmd-theme` package
/// (`ceil(MAX_SYNCED_THEME_BYTES / 3) * 4`).
const MAX_SYNCED_THEME_ENCODED_LEN: usize = MAX_SYNCED_THEME_BYTES.div_ceil(3) * 4;

fn exceeds_setting_limit(key: &str, value: &str) -> bool {
    key == "theme_package" && value.len() > MAX_SYNCED_THEME_ENCODED_LEN
}

/// Synced account-preference key holding E2EE per-workspace Git credentials
/// (HTTPS tokens, SSH private keys, and SSH public keys) for this account's
/// full devices.
pub(crate) const GIT_CREDENTIALS_SETTING: &str = "git_credentials";

/// Plugin/data namespace used by the built-in Git synchronization feature.
pub(crate) const GIT_SYNC_PLUGIN_ID: &str = "org.refmd.git";

/// All UI setting keys (without the `"ui."` prefix) synchronized across an
/// account's full devices, in alphabetical order.
///
/// Enablement toggles (`"features"`, `"core_plugins"`, `"nvim_mode"`) are
/// intentionally excluded so each device controls which built-in features and
/// plugins run locally, while shared configuration (`"features_config"`,
/// `"personal_plugins"`, `"git_credentials"`, `"nvim_init_lua"`, etc.) syncs.
pub const SYNCED_UI_SETTING_KEYS: [&str; 12] = [
    "appearance",
    "bookmarks",
    "features_config",
    "git_credentials",
    "keymap",
    "language",
    "nvim_init_lua",
    "nvim_plugins",
    "nvim_relative_line_numbers",
    "open_mode",
    "personal_plugins",
    "theme_package",
];

/// Whether a UI setting key (without the `"ui."` prefix) is synchronized
/// across the account's full devices.
pub(crate) fn is_synced_ui_setting(name: &str) -> bool {
    SYNCED_UI_SETTING_KEYS.contains(&name)
}

fn value_key(name: &str) -> String {
    format!("ui.{name}")
}

fn timestamp_key(name: &str) -> String {
    format!("ui.ts.{name}")
}

impl Engine {
    /// Stores a UI setting locally and, if it is in [`is_synced_ui_setting`]
    /// and this device is a full device, queues an encrypted
    /// [`AccountPreferences`] object on the account scope.
    ///
    /// Returns `true` when an outbound sync object was queued.
    pub fn set_ui_setting(&mut self, key: &str, value: &str, updated: u64) -> Result<bool, Error> {
        if exceeds_setting_limit(key, value) {
            return Err(Error::Refused("theme_package_too_large"));
        }
        self.set_device_setting(&value_key(key), Some(value.as_bytes()))?;
        if !is_synced_ui_setting(key) {
            return Ok(false);
        }
        let ts = updated.max(self.ui_setting_timestamp(key)?.saturating_add(1));
        self.set_device_setting(&timestamp_key(key), Some(&ts.to_be_bytes()))?;

        if !self.is_full_device()? {
            return Ok(false);
        }
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let Some(log) = self.account_log(&account) else {
            return Ok(false);
        };
        let authority_generation = log.authority_generation();
        let Some(seed) =
            secrets::get_fixed::<32>(self.store().connection(), name::CERTIFICATION_SEED)?
        else {
            return Ok(false);
        };
        let Some(certificate) =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
        else {
            return Ok(false);
        };
        let Some(signing_seed) =
            secrets::get_fixed::<32>(self.store().connection(), name::DEVICE_SIGNING_SEED)?
        else {
            return Ok(false);
        };
        let signing_key = SigningKey::from_seed(SignatureSuite::MlDsa87, signing_seed.as_slice())
            .map_err(|_| Error::Internal("invalid device signing seed"))?;

        let payload = PreferencesPayload {
            entries: vec![PreferenceEntry {
                key: key.to_owned(),
                updated: ts,
                value: Some(value.to_owned()),
            }],
        };
        let mut base = b"account-preferences".to_vec();
        base.extend_from_slice(&account.0);
        base.extend_from_slice(&authority_generation.to_be_bytes());

        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let counter =
                    counters::reserve(transaction, &base, aead::ACCOUNT_PREFERENCES.as_str(), 1)?;
                let prefs = seal_account_preferences(
                    &seed,
                    account,
                    Hash(*certificate),
                    u64::from(authority_generation),
                    counter,
                    &payload,
                    &signing_key,
                )
                .map_err(|_| Error::Internal("seal account preferences"))?;
                let submission = Submission {
                    objects: vec![AnyObject::AccountPreferences(prefs).to_object()],
                };
                outbox::queue(transaction, Scope::Account(account), &submission, ts)?;
                Ok(())
            })?;
        Ok(true)
    }

    /// Applies an incoming [`AccountPreferences`] object if it belongs to this
    /// account, verifies against the account log, and decrypts under this
    /// device's account key. Returns `true` if any local setting changed.
    pub(crate) fn apply_account_preferences(
        &mut self,
        account: Id,
        prefs: &AccountPreferences,
    ) -> Result<bool, Error> {
        if self.account()? != Some(account) {
            return Ok(false);
        }
        let Some(log) = self.account_log(&account) else {
            return Ok(false);
        };
        if verify_account_preferences(log, prefs).is_err() {
            return Ok(false);
        }
        let Some(seed) =
            secrets::get_fixed::<32>(self.store().connection(), name::CERTIFICATION_SEED)?
        else {
            return Ok(false);
        };
        let Ok(payload) = open_account_preferences(&seed, prefs) else {
            return Ok(false);
        };
        let mut changed = false;
        for entry in payload.entries {
            if !is_synced_ui_setting(&entry.key) {
                continue;
            }
            if entry
                .value
                .as_deref()
                .is_some_and(|value| exceeds_setting_limit(&entry.key, value))
            {
                continue;
            }
            let current_ts = self.ui_setting_timestamp(&entry.key)?;
            if entry.updated <= current_ts {
                continue;
            }
            self.set_device_setting(
                &value_key(&entry.key),
                entry.value.as_deref().map(str::as_bytes),
            )?;
            self.set_device_setting(
                &timestamp_key(&entry.key),
                Some(&entry.updated.to_be_bytes()),
            )?;
            if entry.key == GIT_CREDENTIALS_SETTING {
                // Remove legacy device-local rows so forgotten credentials do
                // not linger on disk after remote updates.
                self.delete_plugin_secrets(GIT_SYNC_PLUGIN_ID)?;
            }
            changed = true;
        }
        Ok(changed)
    }

    /// Replays stored [`AccountPreferences`] objects for this account after
    /// the device obtains the account key (enrollment or recovery).
    pub(crate) fn replay_stored_preferences(&mut self) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let (kind, id) = Scope::Account(account).key();
        let raw_objects: Vec<Vec<u8>> = {
            let mut statement = self.store().connection().prepare(
                "SELECT object FROM objects
                 WHERE scope_kind = ?1 AND scope_id = ?2 AND object_type = ?3
                 ORDER BY position",
            )?;
            statement
                .query_map(
                    rusqlite::params![kind, id.to_vec(), ObjectType::AccountPreferences.value()],
                    |row| row.get(0),
                )?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut changed = false;
        for bytes in raw_objects {
            if let Ok(object) = decode::<Object>(&bytes)
                && let Ok(AnyObject::AccountPreferences(prefs)) = object.parse()
                && self.apply_account_preferences(account, &prefs)?
            {
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Parses the synced E2EE Git credentials map if it has been initialized.
    fn git_credentials_map(&self) -> Result<Option<BTreeMap<String, String>>, Error> {
        let Some(bytes) = self.device_setting(&value_key(GIT_CREDENTIALS_SETTING))? else {
            return Ok(None);
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(Some(BTreeMap::new()));
        };
        Ok(Some(serde_json::from_str(&text).unwrap_or_default()))
    }

    /// Reads a built-in Git sync credential from synced account preferences,
    /// falling back to legacy device-local storage until synced credentials
    /// are initialized.
    pub(crate) fn git_credential(&self, name: &str) -> Result<Option<String>, Error> {
        if let Some(map) = self.git_credentials_map()? {
            return Ok(map.get(name).cloned());
        }
        self.plugin_secret(GIT_SYNC_PLUGIN_ID, name)
    }

    /// Stores or deletes a built-in Git sync credential and queues an E2EE
    /// [`AccountPreferences`] update on full devices so all of the user's
    /// own full devices share the credential without exposing it to other
    /// workspace members.
    pub(crate) fn set_git_credential(
        &mut self,
        name: &str,
        value: Option<&str>,
        updated: u64,
    ) -> Result<bool, Error> {
        let mut map = match self.git_credentials_map()? {
            Some(map) => map,
            None => self.plugin_secrets(GIT_SYNC_PLUGIN_ID)?,
        };
        match value {
            Some(secret) => {
                map.insert(name.to_owned(), secret.to_owned());
            }
            None => {
                map.remove(name);
            }
        }
        // Keep legacy local secret table consistent (deleting removed entries).
        self.set_plugin_secret(GIT_SYNC_PLUGIN_ID, name, value)?;
        let json =
            serde_json::to_string(&map).map_err(|_| Error::Internal("encode git credentials"))?;
        self.set_ui_setting(GIT_CREDENTIALS_SETTING, &json, updated)
    }

    /// One-time migration for full devices that already saved local Git sync
    /// credentials before they were synced via [`AccountPreferences`]. Uses
    /// timestamp `1` so any newer remote preference from another device always
    /// wins.
    pub(crate) fn backfill_synced_preferences(&mut self) -> Result<bool, Error> {
        if !self.is_full_device()? {
            return Ok(false);
        }
        let mut queued = false;
        if self.ui_setting_timestamp(GIT_CREDENTIALS_SETTING)? == 0
            && self
                .device_setting(&value_key(GIT_CREDENTIALS_SETTING))?
                .is_none()
        {
            let legacy = self.plugin_secrets(GIT_SYNC_PLUGIN_ID)?;
            if !legacy.is_empty() {
                let json = serde_json::to_string(&legacy)
                    .map_err(|_| Error::Internal("encode git credentials"))?;
                if self.set_ui_setting(GIT_CREDENTIALS_SETTING, &json, 1)? {
                    queued = true;
                }
            }
        }
        Ok(queued)
    }

    fn ui_setting_timestamp(&self, key: &str) -> Result<u64, Error> {
        Ok(self
            .device_setting(&timestamp_key(key))?
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
            .map_or(0, u64::from_be_bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn synced_ui_settings_propagate_across_full_devices_while_local_stay_local() {
        let mut server = LocalServer::default();
        let mut pc =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = pc.create_account(1).unwrap();
        server.sync(&mut pc).unwrap();

        // Synced settings queue outbound objects; local-only settings do not.
        assert!(pc.set_ui_setting("bookmarks", r#"["doc-1"]"#, 100).unwrap());
        assert!(pc.set_ui_setting("open_mode", "rendered", 100).unwrap());
        assert!(
            pc.set_ui_setting("nvim_relative_line_numbers", "true", 100)
                .unwrap()
        );
        assert!(!pc.set_ui_setting("layout", "split", 100).unwrap());
        server.sync(&mut pc).unwrap();

        // A second device restored with the recovery key replays stored preferences.
        let mut ipad =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        ipad.prepare_device(created.account).unwrap();
        server.sync(&mut ipad).unwrap();
        ipad.restore_with_recovery_key(&created.recovery_key, 200)
            .unwrap();
        server.sync(&mut ipad).unwrap();

        assert_eq!(
            ipad.device_setting("ui.bookmarks").unwrap(),
            Some(br#"["doc-1"]"#.to_vec())
        );
        assert_eq!(
            ipad.device_setting("ui.open_mode").unwrap(),
            Some(b"rendered".to_vec())
        );
        assert_eq!(
            ipad.device_setting("ui.nvim_relative_line_numbers")
                .unwrap(),
            Some(b"true".to_vec())
        );
        assert_eq!(ipad.device_setting("ui.layout").unwrap(), None);

        // Live update from iPad syncs back to PC and wins over older timestamp.
        assert!(ipad.set_ui_setting("open_mode", "source", 300).unwrap());
        server.sync(&mut ipad).unwrap();
        server.sync(&mut pc).unwrap();
        assert_eq!(
            pc.device_setting("ui.open_mode").unwrap(),
            Some(b"source".to_vec())
        );

        // Oversized theme packages exceeding MAX_SYNCED_THEME_BYTES are refused.
        let oversized = "A".repeat(super::MAX_SYNCED_THEME_ENCODED_LEN + 1);
        assert!(matches!(
            pc.set_ui_setting("theme_package", &oversized, 400),
            Err(crate::Error::Refused("theme_package_too_large"))
        ));
    }

    #[test]
    fn features_and_git_sync_config_and_credentials_sync_across_full_devices() {
        use std::collections::BTreeSet;

        use serde_json::json;

        use crate::plugin_host::PluginScope;

        let mut server = LocalServer::default();
        let mut alice_pc =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = alice_pc.create_account(1).unwrap();
        server.sync(&mut alice_pc).unwrap();
        let workspace = alice_pc.create_workspace("Notes", 2).unwrap();
        server.sync(&mut alice_pc).unwrap();

        let ws_id = crate::encode_id(&workspace);
        let scope = PluginScope {
            plugin: super::GIT_SYNC_PLUGIN_ID.to_owned(),
            types: Vec::new(),
            workspaces: BTreeSet::from([workspace]),
            reads: true,
            writes: true,
            writes_comments: false,
            personal: false,
            context: BTreeSet::new(),
        };

        // 1. Saving synced feature config queues AccountPreferences, while
        //    per-device feature ON/OFF toggles stay local.
        assert!(
            !alice_pc
                .set_ui_setting("features", r#"{"git_sync":true}"#, 100)
                .unwrap()
        );
        assert!(
            alice_pc
                .set_ui_setting(
                    "features_config",
                    r#"{"daily_notes_config":{"date_format":"%Y-%m-%d"}}"#,
                    100,
                )
                .unwrap()
        );

        // 2. Saving workspace Git config AND personal credentials both mark `wrote = true`.
        let cfg = json!({
            "config": {
                "url": "ssh://git@github.com/org/notes.git",
                "branch": "main",
                "included_documents": [],
                "included_folders": [],
            }
        });
        let data_ans = alice_pc
            .plugin_host_call(
                &scope,
                "data.set",
                &json!({ "place": { "workspace": ws_id }, "value": cfg }),
                101,
            )
            .unwrap();
        assert!(data_ans.wrote);

        let secret_key = format!("workspace:{ws_id}");
        let pubkey_key = format!("workspace:{ws_id}:ssh_pubkey");
        let cred_ans = alice_pc
            .plugin_host_call(
                &scope,
                "credentials.set",
                &json!({ "name": secret_key, "value": "PRIVATE-KEY-MATERIAL" }),
                102,
            )
            .unwrap();
        assert!(cred_ans.wrote);
        let pub_ans = alice_pc
            .plugin_host_call(
                &scope,
                "credentials.set",
                &json!({ "name": pubkey_key, "value": "ssh-ed25519 AAAA..." }),
                103,
            )
            .unwrap();
        assert!(pub_ans.wrote);
        server.sync(&mut alice_pc).unwrap();

        // 3. Second full device of Alice receives features, workspace Git config, AND credentials.
        let mut alice_laptop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        alice_laptop.prepare_device(created.account).unwrap();
        server.sync(&mut alice_laptop).unwrap();
        alice_laptop
            .restore_with_recovery_key(&created.recovery_key, 200)
            .unwrap();
        server.sync(&mut alice_laptop).unwrap();
        server.sync(&mut alice_laptop).unwrap();

        assert_eq!(alice_laptop.device_setting("ui.features").unwrap(), None);
        assert_eq!(
            alice_laptop.device_setting("ui.features_config").unwrap(),
            Some(br#"{"daily_notes_config":{"date_format":"%Y-%m-%d"}}"#.to_vec())
        );
        let got_cfg = alice_laptop
            .plugin_host_call(
                &scope,
                "data.get",
                &json!({ "place": { "workspace": ws_id } }),
                201,
            )
            .unwrap();
        assert_eq!(got_cfg.value, cfg);
        let got_secret = alice_laptop
            .plugin_host_call(
                &scope,
                "credentials.get",
                &json!({ "name": secret_key }),
                202,
            )
            .unwrap();
        assert_eq!(got_secret.value, json!("PRIVATE-KEY-MATERIAL"));
        let got_pub = alice_laptop
            .plugin_host_call(
                &scope,
                "credentials.get",
                &json!({ "name": pubkey_key }),
                203,
            )
            .unwrap();
        assert_eq!(got_pub.value, json!("ssh-ed25519 AAAA..."));

        // 4. Another workspace member (Bob) sees shared workspace Git config, NOT Alice's credentials.
        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let bob_created = bob.create_account(210).unwrap();
        server.sync(&mut bob).unwrap();
        let bob_seq = bob.account_log(&bob_created.account).unwrap().sequence();
        for sequence in 0..=bob_seq {
            let bob_record: Vec<u8> = bob
                .store()
                .connection()
                .query_row(
                    "SELECT record FROM account_records WHERE account = ?1 AND sequence = ?2",
                    rusqlite::params![bob_created.account.0.to_vec(), sequence as i64],
                    |row| row.get(0),
                )
                .unwrap();
            let bob_record = refmd_protocol::wire::decode(&bob_record).unwrap();
            alice_pc
                .add_account_record(bob_created.account, &bob_record)
                .unwrap();
        }
        let bob_account_log = alice_pc.account_log(&bob_created.account).unwrap().clone();
        let editor = alice_pc
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        alice_pc
            .add_member(workspace, &bob_account_log, editor, 220)
            .unwrap();
        server.sync(&mut alice_pc).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut bob).unwrap();

        let bob_cfg = bob
            .plugin_host_call(
                &scope,
                "data.get",
                &json!({ "place": { "workspace": ws_id } }),
                230,
            )
            .unwrap();
        assert_eq!(bob_cfg.value, cfg);
        let bob_secret = bob
            .plugin_host_call(
                &scope,
                "credentials.get",
                &json!({ "name": secret_key }),
                231,
            )
            .unwrap();
        assert_eq!(bob_secret.value, serde_json::Value::Null);
        assert_eq!(bob.device_setting("ui.git_credentials").unwrap(), None);

        // 5. Forgetting a credential on Alice's PC removes it on Alice's laptop too.
        let del_ans = alice_pc
            .plugin_host_call(
                &scope,
                "credentials.set",
                &json!({ "name": secret_key, "value": null }),
                300,
            )
            .unwrap();
        assert!(del_ans.wrote);
        server.sync(&mut alice_pc).unwrap();
        server.sync(&mut alice_laptop).unwrap();
        let after_del = alice_laptop
            .plugin_host_call(
                &scope,
                "credentials.get",
                &json!({ "name": secret_key }),
                301,
            )
            .unwrap();
        assert_eq!(after_del.value, serde_json::Value::Null);
    }

    #[test]
    fn legacy_local_git_secrets_backfill_while_feature_toggles_stay_local() {
        let mut server = LocalServer::default();
        let mut pc =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = pc.create_account(1).unwrap();
        server.sync(&mut pc).unwrap();

        // Device-local enablement toggles must NOT sync across devices.
        pc.set_ui_setting("features", r#"{"git_sync":true}"#, 10)
            .unwrap();
        pc.set_ui_setting("nvim_mode", "true", 10).unwrap();
        // Synced feature config and personal plugin catalog DO sync.
        pc.set_ui_setting("features_config", r#"{"daily_notes_config":{}}"#, 10)
            .unwrap();
        pc.set_ui_setting(
            "personal_plugins",
            r#"{"plugins":{"org.refmd.mermaid":true}}"#,
            10,
        )
        .unwrap();
        // Legacy local git secret is backfilled into synced git_credentials.
        pc.set_plugin_secret(
            super::GIT_SYNC_PLUGIN_ID,
            "workspace:abc",
            Some("ghp_legacy"),
        )
        .unwrap();

        assert!(pc.backfill_synced_preferences().unwrap());
        assert!(!pc.backfill_synced_preferences().unwrap());
        server.sync(&mut pc).unwrap();

        // Another device receives synced config and legacy git credential,
        // but NOT the device-local feature/nvim ON/OFF toggles.
        let mut laptop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        laptop.prepare_device(created.account).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .restore_with_recovery_key(&created.recovery_key, 200)
            .unwrap();
        server.sync(&mut laptop).unwrap();

        assert_eq!(laptop.device_setting("ui.features").unwrap(), None);
        assert_eq!(laptop.device_setting("ui.nvim_mode").unwrap(), None);
        assert_eq!(
            laptop.device_setting("ui.features_config").unwrap(),
            Some(br#"{"daily_notes_config":{}}"#.to_vec())
        );
        assert_eq!(
            laptop.device_setting("ui.personal_plugins").unwrap(),
            Some(br#"{"plugins":{"org.refmd.mermaid":true}}"#.to_vec())
        );
        assert_eq!(
            laptop.git_credential("workspace:abc").unwrap().as_deref(),
            Some("ghp_legacy")
        );

        // Newer remote update from laptop wins over timestamp-1 backfill.
        assert!(
            laptop
                .set_git_credential("workspace:abc", Some("ghp_new"), 500)
                .unwrap()
        );
        server.sync(&mut laptop).unwrap();
        server.sync(&mut pc).unwrap();
        assert_eq!(
            pc.git_credential("workspace:abc").unwrap().as_deref(),
            Some("ghp_new")
        );
    }
}
