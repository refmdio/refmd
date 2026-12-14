//! End-to-end encrypted synchronization of personal UI preferences across an
//! account's full devices.
//!
//! Only keys listed in [`is_synced_ui_setting`] are encrypted and submitted to
//! the account scope; device-specific layout and zoom settings remain local.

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

/// All UI setting keys (without the `"ui."` prefix) synchronized across an
/// account's full devices, in alphabetical order.
pub const SYNCED_UI_SETTING_KEYS: [&str; 11] = [
    "appearance",
    "bookmarks",
    "core_plugins",
    "keymap",
    "language",
    "nvim_init_lua",
    "nvim_mode",
    "nvim_plugins",
    "nvim_relative_line_numbers",
    "open_mode",
    "theme_package",
];

/// Whether a UI setting key (without the `"ui."` prefix) is synchronized
/// across the account's full devices.
pub fn is_synced_ui_setting(name: &str) -> bool {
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
}
