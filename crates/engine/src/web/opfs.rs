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

/// Installs the pool of synchronous access handles as SQLite's default file
/// system, once per worker.
pub async fn install() -> Result<(), String> {
    if pool().is_ok() {
        return Ok(());
    }
    let config = OpfsSAHPoolCfgBuilder::new().directory(DIRECTORY).build();
    // The worker of a page that was just closed or reloaded may still hold
    // the files' access handles for a moment after it released its lock.
    let mut attempt = 0;
    let pool = loop {
        match install_pool::<sqlite_wasm_rs::WasmOsCallback>(&config, true).await {
            Ok(pool) => break pool,
            Err(error) if attempt < 20 && error.to_string().contains("Access Handle") => {
                attempt += 1;
                gloo_timers::future::sleep(std::time::Duration::from_millis(250)).await;
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    POOL.with(|slot| *slot.borrow_mut() = Some(Rc::new(pool)));
    Ok(())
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
