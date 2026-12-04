//! Secrets kept in the encrypted database.

use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

/// Names of the secrets of a device and its account.
pub mod name {
    pub const DEVICE_ID: &str = "device.id";
    pub const DEVICE_SIGNING_SEED: &str = "device.signing-seed";
    pub const DEVICE_ENCRYPTION_SEED: &str = "device.encryption-seed";
    pub const DEVICE_CERTIFICATE: &str = "device.certificate";
    pub const ACCOUNT_ID: &str = "account.id";
    pub const AUTHORITY_GENERATION: &str = "account.authority-generation";
    pub const CERTIFICATION_SEED: &str = "account.certification-seed";
    pub const ENCRYPTION_GENERATION: &str = "account.encryption-generation";
    pub const ENCRYPTION_SEED: &str = "account.encryption-seed";
}

/// Stores a secret, replacing any previous value.
pub fn put(connection: &Connection, name: &str, value: &[u8]) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO secrets (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = excluded.value",
        params![name, value],
    )?;
    Ok(())
}

/// The secret stored under `name`.
pub fn get(connection: &Connection, name: &str) -> rusqlite::Result<Option<Zeroizing<Vec<u8>>>> {
    connection
        .query_row("SELECT value FROM secrets WHERE name = ?1", [name], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .optional()
        .map(|value| value.map(Zeroizing::new))
}

/// The secret stored under `name`, as a fixed-size value.
pub fn get_fixed<const N: usize>(
    connection: &Connection,
    name: &str,
) -> rusqlite::Result<Option<Zeroizing<[u8; N]>>> {
    Ok(get(connection, name)?
        .and_then(|value| value.as_slice().try_into().ok().map(Zeroizing::new)))
}

/// A stored `u32`, such as a generation.
pub fn get_u32(connection: &Connection, name: &str) -> rusqlite::Result<Option<u32>> {
    Ok(get_fixed::<4>(connection, name)?.map(|bytes| u32::from_be_bytes(*bytes)))
}
