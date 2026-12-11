//! Shared browser JS reflection and Blob download/tab-open helpers used by
//! `web_backend::attachments` and `web_backend::transfer`.

use js_sys::{Array, Function, Object, Reflect, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast as _, JsValue};

/// How long a Blob URL opened in a tab stays valid before its contents are
/// released.
const TAB_URL_LIFETIME_MS: i32 = 60_000;

pub enum Offer {
    Download,
    Tab,
}

pub fn error(value: JsValue) -> String {
    value
        .as_string()
        .or_else(|| get(&value, "message").ok()?.as_string())
        .unwrap_or_else(|| "The browser refused.".to_owned())
}

pub fn get(target: &JsValue, name: &str) -> Result<JsValue, String> {
    Reflect::get(target, &JsValue::from_str(name)).map_err(error)
}

pub fn set(target: &JsValue, name: &str, value: &JsValue) -> Result<(), String> {
    Reflect::set(target, &JsValue::from_str(name), value)
        .map(|_| ())
        .map_err(error)
}

pub fn call(target: &JsValue, method: &str, arguments: &[JsValue]) -> Result<JsValue, String> {
    let function: Function = get(target, method)?.dyn_into().map_err(error)?;
    let arguments: Array = arguments.iter().collect();
    Reflect::apply(&function, target, &arguments).map_err(error)
}

/// Offers bytes to the user: as a file download named `name`, or in a new tab.
pub fn offer(name: &str, bytes: &[u8], media_type: &str, offer: Offer) -> Result<(), String> {
    let global = js_sys::global();
    let parts = Array::of1(&Uint8Array::from(bytes));
    let options = Object::new();
    set(&options, "type", &JsValue::from_str(media_type))?;
    let blob_class: Function = get(&global, "Blob")?.dyn_into().map_err(error)?;
    let blob = Reflect::construct(&blob_class, &Array::of2(&parts, &options)).map_err(error)?;
    let url_class = get(&global, "URL")?;
    let url = call(&url_class, "createObjectURL", &[blob])?;
    match offer {
        Offer::Download => {
            let document = get(&global, "document")?;
            let link = call(&document, "createElement", &[JsValue::from_str("a")])?;
            set(&link, "href", &url)?;
            set(&link, "download", &JsValue::from_str(name))?;
            call(&link, "click", &[])?;
            call(&url_class, "revokeObjectURL", &[url])?;
        }
        Offer::Tab => {
            let tab = call(&global, "open", &[url.clone(), JsValue::from_str("_blank")])?;
            if tab.is_null() || tab.is_undefined() {
                call(&url_class, "revokeObjectURL", &[url])?;
                return Err(crate::i18n::tr("attachments.tab_blocked").to_string());
            }
            set(&tab, "opener", &JsValue::NULL)?;
            let revoke = Closure::once_into_js(move || {
                let _ = call(&url_class, "revokeObjectURL", &[url]);
            });
            call(
                &global,
                "setTimeout",
                &[revoke, JsValue::from(TAB_URL_LIFETIME_MS)],
            )?;
        }
    }
    Ok(())
}
