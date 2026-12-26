//! The encrypted local database (docs/storage.md).

pub mod keystore;
pub(crate) mod legacy_migration;
#[cfg(all(feature = "platform-keys", not(target_arch = "wasm32")))]
pub mod platform_keys;
pub(crate) mod schema;
pub(crate) mod snapshots;

use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use zeroize::Zeroizing;

pub use schema::SCHEMA_VERSION;

/// The 256-bit raw key of a database.
pub struct DatabaseKey(Zeroizing<[u8; 32]>);

impl DatabaseKey {
    /// A fresh key from the system random number generator.
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut())?;
        Ok(Self(key))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn hex(&self) -> Zeroizing<String> {
        let mut hex = Zeroizing::new(String::with_capacity(64));
        for byte in self.0.iter() {
            hex.push(char::from_digit(u32::from(byte >> 4), 16).expect("digit"));
            hex.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("digit"));
        }
        hex
    }

    /// The `PRAGMA key` statement that applies the key as a raw key.
    fn pragma(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("PRAGMA key = \"x'{}'\";", self.hex().as_str()))
    }
}

impl core::fmt::Debug for DatabaseKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("DatabaseKey(..)")
    }
}

/// A failure of the local database.
#[derive(Debug)]
pub enum StoreError {
    /// The key does not decrypt the database, or the file is not a database.
    WrongKey,
    /// The database was written by another version of the client, whose
    /// tables or encodings this one does not read: the data must be removed
    /// from this device and the device added to its account again.
    Incompatible,
    Sqlite(rusqlite::Error),
}

impl core::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::WrongKey => formatter.write_str("the database key does not match"),
            Self::Incompatible => formatter
                .write_str("this device's data was written by an incompatible version of RefMD"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// The local database of one account on one server.
pub struct Store {
    connection: Connection,
}

/// Initializes SQLCipher and makes its settings for the whole process,
/// once, before any store's connection opens: a wrong key is reported as an
/// error rather than logged, and memory that held keys is locked and wiped
/// when freed.
///
/// SQLite marks itself initialized before it runs SQLCipher's own
/// initialization, which seeds its random generator, so a second thread that
/// opened a connection meanwhile found SQLite ready and keyed its database
/// before SQLCipher was: the key failed with "sqlcipher not initialized".
/// Every store waits here until the first connection, opened inside this
/// once, has initialized both.
fn configure_process() -> Result<(), StoreError> {
    static CONFIGURED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    CONFIGURED
        .get_or_init(|| {
            Connection::open_in_memory()
                .and_then(|connection| {
                    connection.execute_batch(
                        "PRAGMA cipher_log_level = NONE;
                         PRAGMA cipher_memory_security = ON;",
                    )
                })
                .map_err(|error| error.to_string())
        })
        .clone()
        .map_err(|message| {
            StoreError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                Some(message),
            ))
        })
}

impl Store {
    /// Opens or creates the database at `path` with `key`.
    pub fn open(path: &Path, key: &DatabaseKey) -> Result<Self, StoreError> {
        configure_process()?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Self::unlock(Connection::open_with_flags(path, flags)?, key)
    }

    /// Opens an encrypted database that exists only in memory.
    pub fn open_in_memory(key: &DatabaseKey) -> Result<Self, StoreError> {
        configure_process()?;
        Self::unlock(Connection::open_in_memory()?, key)
    }

    fn unlock(connection: Connection, key: &DatabaseKey) -> Result<Self, StoreError> {
        configure_process()?;
        connection.execute_batch(&key.pragma())?;
        // Configure busy_timeout before the first read so transient lock
        // contention is not misclassified as a wrong database key.
        connection.execute_batch("PRAGMA busy_timeout = 5000;")?;
        // SQLCipher reports a wrong key on the first read.
        if let Err(error) = connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        }) {
            let is_busy = matches!(
                error,
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::DatabaseBusy
                            | rusqlite::ErrorCode::DatabaseLocked,
                        ..
                    },
                    _
                )
            );
            return Err(if is_busy {
                StoreError::Sqlite(error)
            } else {
                StoreError::WrongKey
            });
        }
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        #[cfg(not(target_arch = "wasm32"))]
        connection.execute_batch("PRAGMA journal_mode = WAL;")?;
        let mut store = Self { connection };
        schema::prepare(&mut store.connection)?;
        Ok(store)
    }

    /// Runs `body` in one transaction, which commits if it returns `Ok`.
    /// Inside another transaction, it runs in a savepoint of it.
    pub fn transaction<T, E: From<rusqlite::Error>>(
        &mut self,
        body: impl FnOnce(&Connection) -> Result<T, E>,
    ) -> Result<T, E> {
        if self.connection.is_autocommit() {
            let transaction = self.connection.transaction()?;
            let value = body(&transaction)?;
            transaction.commit()?;
            Ok(value)
        } else {
            let savepoint = self.connection.savepoint()?;
            let value = body(&savepoint)?;
            savepoint.commit()?;
            Ok(value)
        }
    }

    /// The connection, for reads.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Synchronously closes the underlying database file connection by swapping
    /// in an inert in-memory connection, releasing any OPFS synchronous access
    /// handles immediately during worker shutdown even if `Rc` clones of the
    /// owning engine outlive the message handler on the microtask queue.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn close_for_shutdown(&mut self) {
        if let Ok(dummy) = Connection::open_in_memory() {
            let old = std::mem::replace(&mut self.connection, dummy);
            let _ = old.close();
        }
    }

    /// Copies the database to a new file at `path`, encrypted with `key`.
    /// The file must not exist yet.
    pub fn export(&self, path: &Path, key: &DatabaseKey) -> Result<(), StoreError> {
        if path.exists() {
            return Err(StoreError::Sqlite(rusqlite::Error::InvalidPath(
                path.to_owned(),
            )));
        }
        let path_text = path
            .to_str()
            .ok_or_else(|| StoreError::Sqlite(rusqlite::Error::InvalidPath(path.to_owned())))?;
        let hex = key.hex();
        let attach = Zeroizing::new(format!(
            "ATTACH DATABASE ?1 AS export KEY \"x'{}'\"",
            hex.as_str()
        ));
        self.connection.execute(&attach, [path_text])?;
        let exported = self
            .connection
            .query_row("SELECT sqlcipher_export('export')", [], |_| Ok(()))
            .and_then(|()| {
                self.connection.execute_batch(&format!(
                    "PRAGMA export.user_version = {};",
                    schema::SCHEMA_VERSION
                ))
            });
        self.connection.execute_batch("DETACH DATABASE export;")?;
        exported?;
        Ok(())
    }

    /// The schema version of the database.
    #[cfg(test)]
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }
}

// The unit tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
