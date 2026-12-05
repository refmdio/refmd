//! Database keys in the platform credential store: the Keychain on macOS, the
//! Credential Manager on Windows, and the Secret Service on Linux
//! (docs/storage.md, section 2).
//!
//! On a system without a credential store, such as Linux without a Secret
//! Service, keys are kept in files readable only by the user. When a
//! credential store exists but fails, for example because it is locked, the
//! error is reported: falling back to files then would write a key with
//! weaker protection, or open a new, empty store in place of the user's.

use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error as KeyringError};
use zeroize::Zeroizing;

use crate::keystore::{KeyStorage, KeyStorageError};
use crate::store::DatabaseKey;

/// Keys in the platform credential store, with a file fallback.
pub struct PlatformKeyStorage {
    service: String,
    store: Option<Arc<CredentialStore>>,
    #[cfg(unix)]
    fallback: Option<crate::keystore::FileKeyStorage>,
}

impl PlatformKeyStorage {
    /// Keys under the credential store service `service`, falling back to
    /// files in `fallback_directory`.
    pub fn new(service: impl Into<String>, fallback_directory: Option<std::path::PathBuf>) -> Self {
        #[cfg(not(unix))]
        let _ = fallback_directory;
        Self {
            service: service.into(),
            store: platform_store(),
            #[cfg(unix)]
            fallback: fallback_directory
                .and_then(|directory| crate::keystore::FileKeyStorage::new(directory).ok()),
        }
    }

    /// Whether keys go to the platform credential store rather than files.
    pub fn uses_credential_store(&self) -> bool {
        self.store.is_some()
    }

    /// The credential store entry of a key, or `None` without a store.
    fn entry(&self, name: &str) -> Result<Option<Entry>, KeyStorageError> {
        let Some(store) = self.store.as_ref() else {
            return Ok(None);
        };
        Entry::new_in_store(store, &self.service, name)
            .map(Some)
            .map_err(unavailable)
    }

    #[cfg(unix)]
    fn fallback(&self) -> Option<&crate::keystore::FileKeyStorage> {
        self.fallback.as_ref()
    }
}

fn platform_store() -> Option<Arc<CredentialStore>> {
    #[cfg(target_os = "macos")]
    {
        apple_native_keyring_store::keychain::Store::new()
            .ok()
            .map(|store| store as Arc<CredentialStore>)
    }
    #[cfg(target_os = "windows")]
    {
        windows_native_keyring_store::Store::new()
            .ok()
            .map(|store| store as Arc<CredentialStore>)
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        zbus_secret_service_keyring_store::Store::new()
            .ok()
            .map(|store| store as Arc<CredentialStore>)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd"
    )))]
    {
        None
    }
}

fn unavailable(error: KeyringError) -> KeyStorageError {
    KeyStorageError(format!(
        "the system's credential store could not be used ({error}); unlock it and try again"
    ))
}

fn key_from(bytes: Vec<u8>) -> Result<DatabaseKey, KeyStorageError> {
    let bytes = Zeroizing::new(bytes);
    let key: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| KeyStorageError("the stored key has the wrong length".into()))?;
    Ok(DatabaseKey::from_bytes(key))
}

impl KeyStorage for PlatformKeyStorage {
    fn load(&self, name: &str) -> Result<Option<DatabaseKey>, KeyStorageError> {
        if let Some(entry) = self.entry(name)? {
            match entry.get_secret() {
                Ok(secret) => return key_from(secret).map(Some),
                // A key kept in a file while the system had no credential
                // store is read below.
                Err(KeyringError::NoEntry) => {}
                Err(error) => return Err(unavailable(error)),
            }
        }
        #[cfg(unix)]
        if let Some(fallback) = self.fallback() {
            return fallback.load(name);
        }
        Ok(None)
    }

    fn store(&self, name: &str, key: &DatabaseKey) -> Result<(), KeyStorageError> {
        if let Some(entry) = self.entry(name)? {
            return entry.set_secret(key.as_bytes()).map_err(unavailable);
        }
        #[cfg(unix)]
        if let Some(fallback) = self.fallback() {
            return fallback.store(name, key);
        }
        Err(KeyStorageError(
            "no credential store or key directory is available".into(),
        ))
    }

    fn delete(&self, name: &str) -> Result<(), KeyStorageError> {
        if let Some(entry) = self.entry(name)? {
            match entry.delete_credential() {
                Ok(()) | Err(KeyringError::NoEntry) => {}
                Err(error) => return Err(KeyStorageError(error.to_string())),
            }
        }
        #[cfg(unix)]
        if let Some(fallback) = self.fallback() {
            fallback.delete(name)?;
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_files_without_a_credential_store() {
        let directory = tempfile::tempdir().unwrap();
        let storage = PlatformKeyStorage {
            service: "refmd-test".into(),
            store: None,
            fallback: Some(crate::keystore::FileKeyStorage::new(directory.path()).unwrap()),
        };
        assert!(storage.load("key").unwrap().is_none());
        let key = DatabaseKey::generate().unwrap();
        storage.store("key", &key).unwrap();
        assert_eq!(
            storage.load("key").unwrap().unwrap().as_bytes(),
            key.as_bytes()
        );
        storage.delete("key").unwrap();
        assert!(storage.load("key").unwrap().is_none());
    }

    #[test]
    fn a_failing_credential_store_is_reported_not_bypassed() {
        let directory = tempfile::tempdir().unwrap();
        let store: Arc<CredentialStore> = keyring_core::mock::Store::new().unwrap();
        let storage = PlatformKeyStorage {
            service: "refmd-test".into(),
            store: Some(store.clone()),
            fallback: Some(crate::keystore::FileKeyStorage::new(directory.path()).unwrap()),
        };
        let fail_next = || {
            let entry = Entry::new_in_store(&store, "refmd-test", "key").unwrap();
            let mock: &keyring_core::mock::Cred = entry.as_any().downcast_ref().unwrap();
            mock.set_error(KeyringError::NoStorageAccess("locked".into()));
        };
        let key = DatabaseKey::generate().unwrap();
        storage.store("key", &key).unwrap();

        // A locked store is an error, not a missing key.
        fail_next();
        assert!(storage.load("key").is_err());
        assert_eq!(
            storage.load("key").unwrap().unwrap().as_bytes(),
            key.as_bytes()
        );

        // A key is never written to a file while a store exists.
        let entry = Entry::new_in_store(&store, "refmd-test", "third").unwrap();
        let mock: &keyring_core::mock::Cred = entry.as_any().downcast_ref().unwrap();
        mock.set_error(KeyringError::NoStorageAccess("locked".into()));
        assert!(storage.store("third", &key).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
