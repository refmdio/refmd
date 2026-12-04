//! Database keys in the platform credential store: the Keychain on macOS, the
//! Credential Manager on Windows, and the Secret Service on Linux
//! (docs/storage.md, section 2).
//!
//! When the credential store cannot be reached, such as on a Linux system
//! without a Secret Service, keys are kept in files readable only by the user.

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

    fn entry(&self, name: &str) -> Option<Entry> {
        let store = self.store.as_ref()?;
        Entry::new_in_store(store, &self.service, name).ok()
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
        if let Some(entry) = self.entry(name) {
            match entry.get_secret() {
                Ok(secret) => return key_from(secret).map(Some),
                Err(KeyringError::NoEntry) => {}
                // An unreachable store falls back to files below.
                Err(_) => {}
            }
        }
        #[cfg(unix)]
        if let Some(fallback) = self.fallback() {
            return fallback.load(name);
        }
        Ok(None)
    }

    fn store(&self, name: &str, key: &DatabaseKey) -> Result<(), KeyStorageError> {
        if let Some(entry) = self.entry(name)
            && entry.set_secret(key.as_bytes()).is_ok()
        {
            return Ok(());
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
        if let Some(entry) = self.entry(name) {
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
}
