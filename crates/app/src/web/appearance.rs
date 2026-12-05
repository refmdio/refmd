//! Where the web client keeps its appearance: in the browser's local
//! storage, beside the interface's language, so that it applies before
//! sign-in (themes section 9).

use std::rc::Rc;

use gpui_kit::*;

use crate::shared::appearance::{Appearance, AppearanceStorage};

/// The query parameter that opens the client with the default theme
/// (themes section 8).
const DEFAULT_THEME_QUERY: (&str, &str) = ("theme", "default");

/// Entries of the browser's local storage, under a prefix of their own.
struct LocalStorage;

impl LocalStorage {
    fn key(name: &str) -> String {
        format!("refmd.appearance.{name}")
    }

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok().flatten()
    }
}

impl AppearanceStorage for LocalStorage {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        let text = Self::storage()?.get_item(&Self::key(name)).ok().flatten()?;
        Some(text.into_bytes())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let text = std::str::from_utf8(bytes).map_err(|_| "not text".to_owned())?;
        Self::storage()
            .ok_or("no local storage")?
            .set_item(&Self::key(name), text)
            .map_err(|_| "the browser refused to store it".to_owned())
    }

    fn remove(&self, name: &str) {
        if let Some(storage) = Self::storage() {
            let _ = storage.remove_item(&Self::key(name));
        }
    }
}

/// Whether the page was opened with `?theme=default`.
fn opened_with_default_theme() -> bool {
    let search = web_sys::window()
        .and_then(|window| window.location().search().ok())
        .unwrap_or_default();
    search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|pair| pair == DEFAULT_THEME_QUERY)
}

/// Reads the appearance from the browser, uses the default theme when the
/// page was opened with `?theme=default`, and follows the window's
/// appearance.
pub fn init(window: &mut Window, cx: &mut App) {
    Appearance::init(Rc::new(LocalStorage), opened_with_default_theme(), cx);
    Appearance::follow(window, cx);
}
