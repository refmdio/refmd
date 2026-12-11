//! Attachments on the desktop: their contents from the engine, downloaded on
//! demand; saving a copy where the user chooses; and opening one with the
//! system's application, from a private copy that is deleted after an hour
//! or at the next start.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures::channel::oneshot;
use gpui_kit::*;
use refmd_engine::{Engine, Id};

use crate::shared::ItemId;
use crate::shared::attachments::{AttachmentSource, AttachmentStatus};
use crate::shared::backend::Reply;

/// How long a copy opened in another application is kept.
const OPEN_COPY_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// How often old copies are looked for while the client runs.
const CLEANUP_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The directory of the copies, in the data directory.
const OPEN_DIRECTORY: &str = "open";

/// The attachments of the desktop's engine.
pub struct DesktopAttachments {
    engine: Arc<Mutex<Engine>>,
    api: Option<refmd_engine::session::api::Api>,
}

impl DesktopAttachments {
    pub fn new(engine: Arc<Mutex<Engine>>, api: Option<refmd_engine::session::api::Api>) -> Self {
        Self { engine, api }
    }

    fn load(
        engine: &Mutex<Engine>,
        workspace: Id,
        attachment: Id,
    ) -> Result<Option<Vec<u8>>, String> {
        let engine = engine
            .lock()
            .map_err(|_| "the engine is unavailable".to_owned())?;
        let data = engine
            .attachment_data(workspace, attachment)
            .map_err(|error| super::backend::describe(&error))?;
        if data.is_some() {
            let _ = engine.touch_attachment(workspace, attachment, super::backend::now());
        }
        Ok(data.map(|data| data.to_vec()))
    }
}

impl AttachmentSource for DesktopAttachments {
    fn status(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<AttachmentStatus>> {
        let status = self
            .engine
            .lock()
            .map_err(|_| "the engine is unavailable".to_owned())
            .and_then(|engine| {
                engine
                    .attachment_status(workspace.into(), attachment.into())
                    .map_err(|error| super::backend::describe(&error))
            })
            .map(|status| {
                status.map(|status| AttachmentStatus {
                    chunks: status.chunks,
                    held: status.held,
                    size: status.size,
                })
            });
        Box::pin(futures::future::ready(status))
    }

    fn data(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<Vec<u8>>> {
        let (workspace, attachment) = (Id::from(workspace), Id::from(attachment));
        match Self::load(&self.engine, workspace, attachment) {
            Ok(Some(data)) => return Box::pin(futures::future::ready(Ok(Some(data)))),
            Err(error) => return Box::pin(futures::future::ready(Err(error))),
            Ok(None) => {}
        }
        let Some(api) = self.api.clone() else {
            return Box::pin(futures::future::ready(Ok(None)));
        };
        // Downloading blocks, so it runs on its own thread.
        let (sender, receiver) = oneshot::channel();
        let engine = self.engine.clone();
        let started = std::thread::Builder::new()
            .name("refmd-attachment".into())
            .spawn(move || {
                let fetched = refmd_engine::session::run_blocking(
                    api.fetch_attachment(workspace, attachment),
                );
                let result = match fetched {
                    Ok(Ok(())) => Self::load(&engine, workspace, attachment),
                    // Offline, or not uploaded yet: there is nothing to show
                    // now.
                    Ok(Err(_)) | Err(_) => Ok(None),
                };
                let _ = sender.send(result);
            });
        if let Err(error) = started {
            return Box::pin(futures::future::ready(Err(error.to_string())));
        }
        Box::pin(async move { receiver.await.unwrap_or(Ok(None)) })
    }
}

/// The directory of copies opened in other applications, if the client has
/// a data directory.
fn open_directory(cx: &App) -> Option<PathBuf> {
    let platform = cx.try_global::<super::preferences::PlatformGlobal>()?;
    let options = platform.0.options.as_ref()?;
    Some(options.paths.root().join(OPEN_DIRECTORY))
}

/// Deletes all decrypted attachment copies opened in external applications
/// (called on sign-out and account switch so plaintext files never remain on
/// disk for another account).
pub fn clear_open_directory(cx: &App) {
    if let Some(dir) = open_directory(cx) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A file name that stays inside its directory and that other applications
/// accept: no separators, control characters, or leading dots, at most 120
/// characters, keeping the extension.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    let cleaned = if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    };
    if cleaned.chars().count() <= 120 {
        return cleaned;
    }
    let (stem, extension) = match cleaned.rsplit_once('.') {
        Some((stem, extension)) if extension.chars().count() <= 16 => {
            (stem.to_owned(), format!(".{extension}"))
        }
        _ => (cleaned.clone(), String::new()),
    };
    let keep = 120 - extension.chars().count();
    format!("{}{extension}", stem.chars().take(keep).collect::<String>())
}

/// Creates a directory only the user can enter.
fn private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes a private copy of an attachment to open with another application,
/// and returns its path.
pub fn write_copy(directory: &Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    private_directory(directory)?;
    let random = Id::random().map_err(|error| std::io::Error::other(error.to_string()))?;
    let folder = directory.join(
        random.0[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    private_directory(&folder)?;
    let path = folder.join(safe_file_name(name));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(path)
}

/// Deletes copies older than `lifetime`, or every copy when `lifetime` is
/// zero, as at the start.
pub fn delete_copies(directory: &Path, lifetime: Duration) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_none_or(|age| age >= lifetime);
        if old {
            let path = entry.path();
            // Never follows links out of the directory.
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    let _ = std::fs::remove_dir_all(&path);
                }
                Ok(_) => {
                    let _ = std::fs::remove_file(&path);
                }
                Err(_) => {}
            }
        }
    }
}

/// Whether the cleanup of copies runs already.
struct Cleanup;

impl Global for Cleanup {}

/// Deletes every copy left from before, then old copies while the client
/// runs. Runs once per process.
pub fn start_cleanup(cx: &mut App) {
    if cx.has_global::<Cleanup>() {
        return;
    }
    cx.set_global(Cleanup);
    let Some(directory) = open_directory(cx) else {
        return;
    };
    delete_copies(&directory, Duration::ZERO);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(CLEANUP_INTERVAL).await;
            delete_copies(&directory, OPEN_COPY_LIFETIME);
        }
    })
    .detach();
}

/// Opens an attachment with the system's application, from a private copy.
pub fn open(name: &str, data: &[u8], cx: &mut App) -> Result<(), String> {
    let directory =
        open_directory(cx).ok_or_else(|| crate::i18n::tr("sign_in.no_data_folder").to_string())?;
    let path = write_copy(&directory, name, data).map_err(|error| error.to_string())?;
    cx.open_with_system(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{delete_copies, safe_file_name, write_copy};

    #[test]
    fn the_desktop_reads_attachments_from_its_engine() {
        use std::sync::{Arc, Mutex};

        use crate::shared::attachments::AttachmentSource as _;

        let store = refmd_engine::store::Store::open_in_memory(
            &refmd_engine::store::DatabaseKey::generate().unwrap(),
        )
        .unwrap();
        let mut engine = refmd_engine::Engine::open(store).unwrap();
        let mut server = refmd_engine::testing::LocalServer::default();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let workspace = engine.create_workspace("Notes", 2).unwrap();
        server.sync(&mut engine).unwrap();
        let document = engine
            .create_document(workspace, "Plan", "markdown", None, 3)
            .unwrap();
        let attachment = engine
            .add_attachment(workspace, document, b"hello", 4)
            .unwrap();
        let source = super::DesktopAttachments::new(Arc::new(Mutex::new(engine)), None);
        let (workspace, attachment) = (workspace.into(), attachment.into());
        let status = futures::executor::block_on(source.status(workspace, attachment))
            .unwrap()
            .unwrap();
        assert_eq!((status.chunks, status.held, status.size), (1, 1, Some(5)));
        assert_eq!(
            futures::executor::block_on(source.data(workspace, attachment))
                .unwrap()
                .as_deref(),
            Some(&b"hello"[..])
        );
        // Without a connection, an attachment this device lacks can't be had.
        let missing = crate::shared::ItemId([9; 16]);
        assert_eq!(
            futures::executor::block_on(source.status(workspace, missing)).unwrap(),
            None
        );
        assert_eq!(
            futures::executor::block_on(source.data(workspace, missing)).unwrap(),
            None
        );
    }

    #[test]
    fn file_names_stay_inside_their_directory() {
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name("a\u{0}b.pdf"), "a_b.pdf");
        assert_eq!(safe_file_name("  "), "attachment");
        let long = format!("{}.pdf", "x".repeat(300));
        let safe = safe_file_name(&long);
        assert_eq!(safe.chars().count(), 120);
        assert!(safe.ends_with(".pdf"));
    }

    #[test]
    fn copies_are_private_and_deleted() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("open");
        let path = write_copy(&directory, "notes.txt", b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        assert!(path.starts_with(&directory));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &std::path::Path| {
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777
            };
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            assert_eq!(mode(&directory), 0o700);
        }
        // Recent copies stay while the client runs; every copy goes at the
        // start.
        delete_copies(&directory, Duration::from_secs(3600));
        assert!(path.exists());
        delete_copies(&directory, Duration::ZERO);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
    }
}
