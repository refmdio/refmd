//! Where the desktop client keeps its appearance: in the data directory,
//! beside the interface's language, so that it applies before sign-in
//! (themes section 9).

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;

use super::Platform;
use crate::shared::appearance::{Appearance, AppearanceStorage, NoStorage};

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

impl AppearanceStorage for DataDirectory {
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
}

/// Reads the appearance from the data directory, uses the default theme when
/// the client was started with [`DEFAULT_THEME_FLAG`], and follows the
/// window's appearance.
pub fn init(platform: &Platform, window: &mut Window, cx: &mut App) {
    let storage: Rc<dyn AppearanceStorage> = match &platform.options {
        Some(options) => Rc::new(DataDirectory {
            root: options.paths.root().to_path_buf(),
        }),
        None => Rc::new(NoStorage),
    };
    let safe = std::env::args().any(|argument| argument == DEFAULT_THEME_FLAG);
    Appearance::init(storage, safe, cx);
    Appearance::follow(window, cx);
}

#[cfg(test)]
mod tests {
    use super::DataDirectory;
    use crate::shared::appearance::AppearanceStorage as _;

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
