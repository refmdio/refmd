//! Browser language persistence, loading screen removal, and language selector.

use super::*;

/// Where the language the user chose is kept in this browser.
const LANGUAGE_KEY: &str = "refmd.language";

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// The language the user chose in this browser, if any.
fn chosen_language() -> Option<Language> {
    local_storage()?
        .get_item(LANGUAGE_KEY)
        .ok()
        .flatten()
        .and_then(|tag| Language::from_tag(&tag))
}

/// Removes the page's loading screen (`#app-loading`), which covers the
/// window until it has drawn.
pub fn remove_loading_screen() {
    if let Some(screen) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("app-loading"))
    {
        screen.remove();
    }
}

/// Applies the language the user chose, or the browser's.
pub fn apply_language() {
    let system = web_sys::window().and_then(|window| window.navigator().language());
    crate::i18n::apply(chosen_language(), system.as_deref());
    // The page states the interface's language (WCAG 3.1.1), for assistive
    // technology and the browser's own text handling.
    if let Some(root) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.document_element())
    {
        let _ = root.set_attribute("lang", crate::i18n::current().tag());
    }
}

/// Records `choice` in local storage (or clears it for `None` to follow the
/// browser) and applies it without triggering outbound account sync.
fn apply_language_choice(choice: Option<Language>, cx: &mut App) {
    if let Some(storage) = local_storage() {
        let _ = match choice {
            Some(language) => storage.set_item(LANGUAGE_KEY, language.tag()),
            None => storage.remove_item(LANGUAGE_KEY),
        };
    }
    apply_language();
    fonts::interface_language_changed(crate::i18n::current(), cx);
}

/// Records the language the user chose, or `None` to follow the browser,
/// applies it, and notifies account sync.
pub(super) fn choose_language(choice: Option<Language>, cx: &mut App) {
    apply_language_choice(choice, cx);
    crate::shared::appearance::LanguageSync::notify(choice, cx);
}

/// How this browser keeps the user's choice of language.
pub const LANGUAGE_STORE: web_backend::LanguageStore = web_backend::LanguageStore {
    chosen: chosen_language,
    choose: choose_language,
    apply_synced: apply_language_choice,
};

/// The choice of the interface's language.
pub fn language_choice() -> AnyElement {
    web_backend::language_choice(LANGUAGE_STORE)
}
