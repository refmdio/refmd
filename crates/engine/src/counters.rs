//! Sender counters and header sequence numbers, persisted before use
//! (docs/storage.md, section 5).

use refmd_protocol::wire::ops::SenderCounter;
use rusqlite::{Connection, OptionalExtension, params};

/// Reserves `count` encryptions under the base key named `base` and `label`,
/// and returns the generation to use for all of them.
pub fn reserve(
    connection: &Connection,
    base: &[u8],
    label: &str,
    count: u32,
) -> rusqlite::Result<u32> {
    let current: Option<(u32, u32)> = connection
        .query_row(
            "SELECT generation, reserved FROM sender_counters WHERE base = ?1 AND label = ?2",
            params![base, label],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (generation, reserved) = match current {
        Some((generation, reserved))
            if u64::from(reserved) + u64::from(count) <= u64::from(SenderCounter::LIMIT) =>
        {
            (generation, reserved + count)
        }
        Some((generation, _)) => (generation + 1, count),
        None => (0, count),
    };
    connection.execute(
        "INSERT INTO sender_counters (base, label, generation, reserved) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (base, label) DO UPDATE SET generation = excluded.generation, reserved = excluded.reserved",
        params![base, label, generation, reserved],
    )?;
    Ok(generation)
}

/// Allocates the next header sequence number of a resource.
pub fn next_header_sequence(
    connection: &Connection,
    workspace: &[u8; 16],
    resource: &[u8; 16],
) -> rusqlite::Result<u64> {
    let next: Option<i64> = connection
        .query_row(
            "SELECT next FROM header_sequences WHERE workspace = ?1 AND resource = ?2",
            params![workspace.as_slice(), resource.as_slice()],
            |row| row.get(0),
        )
        .optional()?;
    let sequence = next.unwrap_or(0);
    connection.execute(
        "INSERT INTO header_sequences (workspace, resource, next) VALUES (?1, ?2, ?3)
         ON CONFLICT (workspace, resource) DO UPDATE SET next = excluded.next",
        params![workspace.as_slice(), resource.as_slice(), sequence + 1],
    )?;
    Ok(sequence as u64)
}
