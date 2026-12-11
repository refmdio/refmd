//! Where the desktop client keeps its appearance: in the data directory,
//! beside the interface's language, so that it applies before sign-in
//! (themes section 9).

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;

use super::Platform;
use crate::shared::appearance::{Appearance, AppearanceHost, NoStorage};
use crate::shared::theme_package::MAX_PACKAGE;
use futures::future::LocalBoxFuture;

/// The command-line flag that starts the client with the default theme
/// (themes section 8).
pub const DEFAULT_THEME_FLAG: &str = "--default-theme";

/// Files in the data directory. Names are the storage's own (`appearance.json`,
/// `themes/{hash}.refmd-theme`) and never come from a theme.
struct DataDirectory {
    root: PathBuf,
}

impl DataDirectory {
    fn path(&self, name: &str) -> Option<PathBuf> {
        // Only plain relative names of at most one directory level.
        let parts: Vec<&str> = name.split('/').collect();
        let plain = |part: &&str| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        (parts.len() <= 2 && parts.iter().all(plain)).then(|| self.root.join(name))
    }
}

impl AppearanceHost for DataDirectory {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(name)?).ok()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.path(name).ok_or("invalid name")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        // Written beside the file and renamed, so that a crash leaves the
        // previous version.
        let temporary = path.with_extension("partial");
        std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, &path).map_err(|error| error.to_string())
    }

    fn remove(&self, name: &str) {
        if let Some(path) = self.path(name) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn pick_package(
        &self,
        cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Option<Vec<u8>>, String>> {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let reader = cx.background_executor().clone();
        Box::pin(async move {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return Ok(None);
            };
            let Some(path) = paths.into_iter().next() else {
                return Ok(None);
            };
            reader
                .spawn(async move { read_package_file(&path) })
                .await
                .map(Some)
        })
    }

    fn download(
        &self,
        address: &str,
        cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Vec<u8>, String>> {
        let address = address.to_owned();
        let task = cx
            .background_executor()
            .spawn(async move { download(&address) });
        Box::pin(task)
    }
}

/// Reads a package file the user picked, refusing a file too large to be a
/// package before reading it.
fn read_package_file(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.len() > MAX_PACKAGE as u64 {
        return Err(crate::i18n::tr("theme.invalid.too_large").to_string());
    }
    std::fs::read(path).map_err(|error| error.to_string())
}

/// Downloads a package; blocks, so it runs on a background thread.
fn download(address: &str) -> Result<Vec<u8>, String> {
    let url: url::Url = address.parse().map_err(|_| "invalid address".to_owned())?;
    let response = refmd_engine::session::run_blocking(refmd_engine::session::fetch::fetch(
        refmd_engine::session::fetch::FetchRequest {
            method: "GET".into(),
            url,
            headers: vec![("Accept".into(), "application/zip".into())],
            body: Vec::new(),
        },
    ))
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    if response.status != 200 {
        return Err(format!("HTTP {}", response.status));
    }
    if response.body.len() > MAX_PACKAGE {
        return Err(crate::i18n::tr("theme.invalid.too_large").to_string());
    }
    Ok(response.body)
}

/// Initializes the desktop client with the built-in default theme until an
/// account is active, so no previous account's theme leaks onto the sign-in
/// screen or across accounts.
pub fn init(_platform: &Platform, window: &mut Window, cx: &mut App) {
    let safe = std::env::args().any(|argument| argument == DEFAULT_THEME_FLAG);
    Appearance::init(Rc::new(NoStorage), safe, cx);
    Appearance::follow(window, cx);
}

/// Loads `(server, account)`'s isolated appearance settings and theme packages.
pub fn activate_account(
    platform: &Platform,
    server: &str,
    account: &refmd_protocol::wire::Id,
    window: &mut Window,
    cx: &mut App,
) {
    let storage: Rc<dyn AppearanceHost> = match (
        &platform.options,
        refmd_engine::session::Server::parse(server).ok(),
    ) {
        (Some(options), Some(parsed)) => Rc::new(DataDirectory {
            root: options.paths.account_directory(&parsed, account),
        }),
        _ => Rc::new(NoStorage),
    };
    Appearance::switch_host(storage, Some(window), cx);
}

/// Deletes `(server, account)`'s appearance record and installed theme
/// packages from disk (used on explicit sign-out or device revocation).
pub fn clear_account(platform: &Platform, server: &str, account: &refmd_protocol::wire::Id) {
    let Some(options) = &platform.options else {
        return;
    };
    if let Ok(parsed) = refmd_engine::session::Server::parse(server) {
        let _ = std::fs::remove_dir_all(options.paths.account_directory(&parsed, account));
    }
    // Remove legacy unscoped appearance files if present.
    let _ = std::fs::remove_file(options.paths.root().join("appearance.json"));
    let _ = std::fs::remove_dir_all(options.paths.root().join("themes"));
}

#[cfg(test)]
mod tests {
    use super::DataDirectory;
    use crate::shared::appearance::AppearanceHost as _;

    #[test]
    fn names_stay_inside_the_data_directory() {
        let directory = tempfile::tempdir().unwrap();
        let storage = DataDirectory {
            root: directory.path().to_path_buf(),
        };
        storage.write("appearance.json", b"{}").unwrap();
        assert_eq!(storage.read("appearance.json").unwrap(), b"{}");
        storage.write("themes/abc.refmd-theme", b"zip").unwrap();
        assert_eq!(storage.read("themes/abc.refmd-theme").unwrap(), b"zip");
        for name in [
            "../outside",
            "/etc/passwd",
            "themes/../../x",
            "a/b/c",
            "",
            "themes/",
        ] {
            assert!(storage.write(name, b"x").is_err(), "{name}");
            assert!(storage.read(name).is_none(), "{name}");
        }
        storage.remove("appearance.json");
        assert!(storage.read("appearance.json").is_none());
    }
}
