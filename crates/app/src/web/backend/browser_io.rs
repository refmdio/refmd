//! Shared browser JS reflection and Blob download/tab-open helpers used by
//! `web::backend::attachments` and `web::backend::transfer`.

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;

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

pub async fn wait(promise: JsValue) -> Result<JsValue, String> {
    JsFuture::from(Promise::from(promise)).await.map_err(error)
}

/// Synchronously creates and clicks an `<input type="file">` (preserving user
/// activation) and returns `(input, chosen_promise)` that resolves on `change`
/// or `cancel`.
pub fn open_file_input(
    accept: Option<&str>,
    directory: bool,
) -> Result<(JsValue, Promise), String> {
    let document = get(&js_sys::global(), "document")?;
    let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
    set(&input, "type", &JsValue::from_str("file"))?;
    if directory {
        set(&input, "multiple", &JsValue::TRUE)?;
        set(&input, "webkitdirectory", &JsValue::TRUE)?;
    }
    if let Some(accept) = accept {
        set(&input, "accept", &JsValue::from_str(accept))?;
    }
    // Attach the hidden input to `document.body` so Safari/iOS does not GC a
    // detached element before the asynchronous `change` / `cancel` event fires.
    if let Ok(style) = get(&input, "style") {
        let _ = set(&style, "display", &JsValue::from_str("none"));
    }
    if let Ok(body) = get(&document, "body")
        && !body.is_null()
        && !body.is_undefined()
    {
        let _ = call(&body, "appendChild", std::slice::from_ref(&input));
    }
    let chosen = Promise::new(&mut |resolve, _| {
        for event in ["change", "cancel"] {
            let resolve = resolve.clone();
            let input_ref = input.clone();
            let listener = Closure::once_into_js(move || {
                let _ = call(&input_ref, "remove", &[]);
                resolve.call0(&JsValue::NULL).ok();
            });
            call(
                &input,
                "addEventListener",
                &[JsValue::from_str(event), listener],
            )
            .ok();
        }
    });
    call(&input, "click", &[])?;
    Ok((input, chosen))
}

/// Waits for `open_file_input` and reads the first chosen file's `(name, bytes)`,
/// returning `Ok(None)` when cancelled or `Err(too_large_err)` if over `max_bytes`.
pub async fn read_single_file(
    input: JsValue,
    chosen: Promise,
    max_bytes: f64,
    too_large_err: String,
) -> Result<Option<(String, Vec<u8>)>, String> {
    JsFuture::from(chosen).await.map_err(error)?;
    let list = get(&input, "files")?;
    if get(&list, "length")?.as_f64().unwrap_or(0.0) < 1.0 {
        return Ok(None);
    }
    let file = call(&list, "item", &[JsValue::from(0)])?;
    if get(&file, "size")?.as_f64().unwrap_or(0.0) > max_bytes {
        return Err(too_large_err);
    }
    let name = get(&file, "name")?.as_string().unwrap_or_default();
    let buffer = wait(call(&file, "arrayBuffer", &[])?).await?;
    Ok(Some((name, Uint8Array::new(&buffer).to_vec())))
}

/// Opens a single-file picker and reads the chosen file's `(name, bytes)`.
pub async fn pick_single_file(
    accept: Option<&str>,
    max_bytes: f64,
    too_large_err: String,
) -> Result<Option<(String, Vec<u8>)>, String> {
    let (input, chosen) = open_file_input(accept, false)?;
    read_single_file(input, chosen, max_bytes, too_large_err).await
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
            // Defer revoking the object URL so the browser finishes starting
            // the download before the Blob URL is invalidated.
            let revoke = Closure::once_into_js(move || {
                let _ = call(&url_class, "revokeObjectURL", &[url]);
            });
            call(
                &global,
                "setTimeout",
                &[revoke, JsValue::from(TAB_URL_LIFETIME_MS)],
            )?;
        }
        Offer::Tab => {
            let tab = call(&global, "open", &[url.clone(), JsValue::from_str("_blank")])?;
            if tab.is_null() || tab.is_undefined() {
                // Safari/iOS may block `window.open` after async decryption;
                // fall back to triggering a download link instead of failing.
                let document = get(&global, "document")?;
                let link = call(&document, "createElement", &[JsValue::from_str("a")])?;
                set(&link, "href", &url)?;
                set(&link, "download", &JsValue::from_str(name))?;
                call(&link, "click", &[])?;
            } else {
                set(&tab, "opener", &JsValue::NULL)?;
            }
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
