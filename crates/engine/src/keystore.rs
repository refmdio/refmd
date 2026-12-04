//! Storage of the database key outside the database (docs/storage.md,
//! section 2).
//!
//! Each platform provides an implementation: the credential store on native
//! targets, a file on systems without one, and a WebCrypto-wrapped key in the
//! browser. The engine depends only on this interface.

use std::collections::BTreeMap;
use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::store::DatabaseKey;

/// A place that keeps database keys by name.
pub trait KeyStorage {
    /// The key stored under `name`, if any.
    fn load(&self, name: &str) -> Result<Option<DatabaseKey>, KeyStorageError>;

    /// Stores `key` under `name`, replacing any key stored before.
    fn store(&self, name: &str, key: &DatabaseKey) -> Result<(), KeyStorageError>;

    /// Deletes the key stored under `name`.
    fn delete(&self, name: &str) -> Result<(), KeyStorageError>;
}

/// A failure of a key storage.
#[derive(Debug)]
pub struct KeyStorageError(pub String);

impl core::fmt::Display for KeyStorageError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "key storage: {}", self.0)
    }
}

impl std::error::Error for KeyStorageError {}

/// Returns the key stored under `name`, generating and storing one first if
/// there is none.
pub fn load_or_create(
    storage: &(impl KeyStorage + ?Sized),
    name: &str,
) -> Result<DatabaseKey, KeyStorageError> {
    if let Some(key) = storage.load(name)? {
        return Ok(key);
    }
    let key = DatabaseKey::generate().map_err(|error| KeyStorageError(error.to_string()))?;
    storage.store(name, &key)?;
    Ok(key)
}

/// Keys held in memory, for tests and for clients that never persist.
#[derive(Default)]
pub struct MemoryKeyStorage {
    keys: Mutex<BTreeMap<String, Zeroizing<[u8; 32]>>>,
}

impl KeyStorage for MemoryKeyStorage {
    fn load(&self, name: &str) -> Result<Option<DatabaseKey>, KeyStorageError> {
        let keys = self
            .keys
            .lock()
            .map_err(|_| KeyStorageError("poisoned".into()))?;
        Ok(keys.get(name).map(|key| DatabaseKey::from_bytes(**key)))
    }

    fn store(&self, name: &str, key: &DatabaseKey) -> Result<(), KeyStorageError> {
        let mut keys = self
            .keys
            .lock()
            .map_err(|_| KeyStorageError("poisoned".into()))?;
        keys.insert(name.to_owned(), Zeroizing::new(*key.as_bytes()));
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), KeyStorageError> {
        let mut keys = self
            .keys
            .lock()
            .map_err(|_| KeyStorageError("poisoned".into()))?;
        keys.remove(name);
        Ok(())
    }
}

/// Keys in files readable only by the user, for command-line clients on
/// systems without a credential store.
#[cfg(unix)]
pub struct FileKeyStorage {
    directory: std::path::PathBuf,
}

#[cfg(unix)]
impl FileKeyStorage {
    /// Keys in `directory`, which is created with mode 0700 if needed.
    pub fn new(directory: impl Into<std::path::PathBuf>) -> Result<Self, KeyStorageError> {
        use std::os::unix::fs::DirBuilderExt;

        let directory = directory.into();
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|error| KeyStorageError(error.to_string()))?;
        Ok(Self { directory })
    }

    fn path(&self, name: &str) -> Result<std::path::PathBuf, KeyStorageError> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        {
            return Err(KeyStorageError("invalid key name".into()));
        }
        Ok(self.directory.join(format!("{name}.key")))
    }
}

#[cfg(unix)]
impl KeyStorage for FileKeyStorage {
    fn load(&self, name: &str) -> Result<Option<DatabaseKey>, KeyStorageError> {
        match std::fs::read(self.path(name)?) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let key: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeyStorageError("corrupt key file".into()))?;
                Ok(Some(DatabaseKey::from_bytes(key)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(KeyStorageError(error.to_string())),
        }
    }

    fn store(&self, name: &str, key: &DatabaseKey) -> Result<(), KeyStorageError> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let path = self.path(name)?;
        let temporary = path.with_extension("tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| KeyStorageError(error.to_string()))?;
        file.write_all(key.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|error| KeyStorageError(error.to_string()))?;
        std::fs::rename(&temporary, &path).map_err(|error| KeyStorageError(error.to_string()))
    }

    fn delete(&self, name: &str) -> Result<(), KeyStorageError> {
        match std::fs::remove_file(self.path(name)?) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(KeyStorageError(error.to_string()))
            }
            _ => Ok(()),
        }
    }
}
