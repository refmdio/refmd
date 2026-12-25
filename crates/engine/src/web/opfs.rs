//! The database files of the web client, in the origin private file system
//! (docs/storage.md, sections 1 and 3).
//!
//! Synchronous access handles are available only in dedicated workers, so the
//! store and the engine run in one.

use std::cell::RefCell;
use std::rc::Rc;

use rsqlite_vfs::VfsFilesManager as _;
use sqlite_wasm_vfs::sahpool::{OpfsSAHPoolCfgBuilder, OpfsSAHPoolUtil, install as install_pool};

thread_local! {
    static POOL: RefCell<Option<Rc<OpfsSAHPoolUtil>>> = const { RefCell::new(None) };
}

/// The directory of the pool in the origin private file system.
const DIRECTORY: &str = "refmd";

fn pool() -> Result<Rc<OpfsSAHPoolUtil>, String> {
    POOL.with(|pool| pool.borrow().clone())
        .ok_or_else(|| "the file pool is not installed".to_owned())
}

/// Backoff steps (ms) while waiting for a closing tab's OPFS synchronous access
/// handle to finish releasing, capped at `MAX_INSTALL_WAIT_MS` total.
const INSTALL_BACKOFF_MS: [u64; 6] = [20, 40, 80, 120, 200, 250];
const MAX_INSTALL_WAIT_MS: u64 = 5_000;

fn is_access_handle_busy(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("access handle")
        || lower.contains("nomodificationallowederror")
        || lower.contains("locked")
}

/// Installs the pool of synchronous access handles as SQLite's default file
/// system, once per worker.
pub async fn install() -> Result<(), String> {
    if pool().is_ok() {
        return Ok(());
    }
    let config = OpfsSAHPoolCfgBuilder::new().directory(DIRECTORY).build();
    // The worker of a page that was just closed or reloaded may still hold
    // the files' access handles for a moment after it released its lock.
    let mut attempt = 0usize;
    let mut waited_ms = 0u64;
    let pool = loop {
        match install_pool::<sqlite_wasm_rs::WasmOsCallback>(&config, true).await {
            Ok(pool) => break pool,
            Err(error) => {
                let message = error.to_string();
                let delay_ms = INSTALL_BACKOFF_MS
                    .get(attempt)
                    .copied()
                    .unwrap_or(*INSTALL_BACKOFF_MS.last().unwrap());
                if waited_ms < MAX_INSTALL_WAIT_MS && is_access_handle_busy(&message) {
                    attempt += 1;
                    waited_ms += delay_ms;
                    gloo_timers::future::sleep(std::time::Duration::from_millis(delay_ms)).await;
                } else {
                    return Err(message);
                }
            }
        }
    };
    POOL.with(|slot| *slot.borrow_mut() = Some(Rc::new(pool)));
    Ok(())
}

/// Synchronously unregisters the VFS and closes every OPFS synchronous access
/// handle held by this worker so a replacement worker after page reload can
/// open OPFS without waiting for worker garbage collection.
pub fn pause() {
    POOL.with(|slot| {
        if let Some(pool) = slot.borrow_mut().take() {
            let _ = pool.pause();
        }
    });
}

/// Makes room for `files` more files: a database and its journal each take a
/// slot of the pool.
pub async fn reserve(files: usize) -> Result<(), String> {
    let pool = pool()?;
    let used = pool.len().map_err(|error| error.to_string())?;
    pool.ensure_capacity(used + files)
        .await
        .map_err(|error| error.to_string())
}

/// The names of the files in the pool.
pub fn names() -> Result<Vec<String>, String> {
    pool()?.names().map_err(|error| error.to_string())
}

/// Whether the file `name` exists.
pub fn exists(name: &str) -> bool {
    pool().is_ok_and(|pool| pool.contains(name).unwrap_or(false))
}

/// Deletes the file `name` and its journal.
pub fn remove(name: &str) -> Result<(), String> {
    let pool = pool()?;
    for file in [name.to_owned(), format!("{name}-journal")] {
        pool.remove(&file).map_err(|error| error.to_string())?;
    }
    Ok(())
}
