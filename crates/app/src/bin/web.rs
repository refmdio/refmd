#![no_main]

use std::borrow::Cow;
use std::cell::OnceCell;

/// The browser has no font database, so the default UI font is bundled.
const IBM_PLEX_SANS: &[u8] = include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf");

thread_local! {
    static APPLICATION: OnceCell<gpui_kit::ApplicationHandle> = const { OnceCell::new() };
}

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_kit::platform::web_init();

    let application = gpui_kit::platform::single_threaded_web().run_embedded(|cx| {
        cx.text_system()
            .add_fonts(vec![Cow::Borrowed(IBM_PLEX_SANS)])
            .expect("failed to load the bundled font");
        app::open(cx);
    });

    APPLICATION.with(|slot| {
        assert!(
            slot.set(application).is_ok(),
            "the application was already started"
        );
    });
}
