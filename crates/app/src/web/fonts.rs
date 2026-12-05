//! Fonts loaded on demand (docs/technology.md, section 3.2): the page starts
//! with a Latin font only. When text needs characters no loaded font has,
//! GPUI reports them; the subsets of the manifest that cover them are fetched
//! from this origin, checked against their SHA-384 hashes, and added to the
//! text system, and the windows are drawn again. The subset of the
//! interface's messages in its language is loaded as soon as it is chosen.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Global, Subscription};
use js_sys::{ArrayBuffer, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::i18n::Language;
use crate::web_fonts::Fonts;

/// Where the subsets are served, by file name.
const PATH: &str = "/fonts/web/";

/// The manifest, as `packaging/web-fonts.py` built it.
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/web_fonts.json"));

struct WebFonts {
    fonts: Rc<RefCell<Fonts>>,
    _missing: Subscription,
}

impl Global for WebFonts {}

/// Starts loading fonts on demand, and the subset of the interface's
/// messages if the interface is not in English.
pub fn install(cx: &mut App) {
    let fonts = Rc::new(RefCell::new(Fonts::parse(MANIFEST)));
    if fonts.borrow().is_empty() {
        return;
    }
    let reported = fonts.clone();
    let missing = cx.on_missing_glyphs(move |missing, cx| {
        let points = missing
            .iter()
            .flat_map(|glyph| glyph.grapheme().chars())
            .map(u32::from);
        let wanted = reported.borrow_mut().wanted(points);
        for subset in wanted {
            load(reported.clone(), subset, cx);
        }
    });
    cx.set_global(WebFonts {
        fonts,
        _missing: missing,
    });
    interface_language_changed(crate::i18n::current(), cx);
}

/// Loads the subset of the interface's messages in `language`.
pub fn interface_language_changed(language: Language, cx: &mut App) {
    let Some(fonts) = cx
        .try_global::<WebFonts>()
        .map(|global| global.fonts.clone())
    else {
        return;
    };
    let wanted = fonts.borrow_mut().wanted_for_language(language.tag());
    for subset in wanted {
        load(fonts.clone(), subset, cx);
    }
}

/// Fetches a subset, checks it, and adds it to the text system.
fn load(fonts: Rc<RefCell<Fonts>>, subset: usize, cx: &mut App) {
    let (file, sha384) = {
        let fonts = fonts.borrow();
        let (file, sha384) = fonts.source(subset);
        (file.to_owned(), sha384.to_owned())
    };
    cx.spawn(async move |cx| {
        let result = fetch_verified(&format!("{PATH}{file}"), &sha384).await;
        cx.update(|cx| {
            let mut state = fonts.borrow_mut();
            match result.and_then(|bytes| {
                cx.text_system()
                    .add_fonts(vec![Cow::Owned(bytes)])
                    .map_err(|error| error.to_string())
            }) {
                Ok(()) => {
                    state.finished(subset, true);
                    drop(state);
                    cx.refresh_windows();
                }
                Err(error) => {
                    state.finished(subset, false);
                    web_sys::console::warn_1(
                        &format!("couldn't load the font subset {file}: {error}").into(),
                    );
                }
            }
        });
    })
    .detach();
}

/// Fetches a file from this origin and checks it against its SHA-384 hash,
/// given in hexadecimal.
pub async fn fetch_verified(path: &str, sha384: &str) -> Result<Vec<u8>, String> {
    let window = web_sys::window().ok_or("no window")?;
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str(path))
        .await
        .map_err(|error| format!("{error:?}"))?
        .dyn_into()
        .map_err(|_| "not a response")?;
    if !response.ok() {
        return Err(format!("status {}", response.status()));
    }
    let buffer: ArrayBuffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|error| format!("{error:?}"))?,
    )
    .await
    .map_err(|error| format!("{error:?}"))?
    .dyn_into()
    .map_err(|_| "not a buffer")?;
    let subtle = window
        .crypto()
        .map_err(|error| format!("{error:?}"))?
        .subtle();
    let digest: ArrayBuffer = JsFuture::from(
        subtle
            .digest_with_str_and_buffer_source("SHA-384", &buffer)
            .map_err(|error| format!("{error:?}"))?,
    )
    .await
    .map_err(|error| format!("{error:?}"))?
    .dyn_into()
    .map_err(|_| "not a digest")?;
    let digest: String = Uint8Array::new(&digest)
        .to_vec()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if digest != sha384 {
        return Err("its hash does not match the manifest".to_owned());
    }
    Ok(Uint8Array::new(&buffer).to_vec())
}
