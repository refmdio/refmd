//! Where the web client keeps its appearance (themes section 9): the record
//! of the user's choices in the browser's local storage, beside the
//! interface's language, so that it applies before sign-in, and theme
//! packages in the browser's cache storage, which holds large files.

use std::rc::Rc;

use futures::future::LocalBoxFuture;
use gpui_kit::*;
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::shared::appearance::{Appearance, AppearanceHost};
use crate::shared::theme_package::MAX_PACKAGE;

/// The query parameter that opens the client with the default theme
/// (themes section 8).
const DEFAULT_THEME_QUERY: (&str, &str) = ("theme", "default");

/// The cache that holds theme packages.
const PACKAGE_CACHE: &str = "refmd-themes";

struct BrowserHost;

impl BrowserHost {
    fn key(name: &str) -> String {
        format!("refmd.appearance.{name}")
    }

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok().flatten()
    }
}

fn get(target: &JsValue, name: &str) -> Result<JsValue, String> {
    Reflect::get(target, &JsValue::from_str(name)).map_err(message)
}

fn set(target: &JsValue, name: &str, value: &JsValue) -> Result<(), String> {
    Reflect::set(target, &JsValue::from_str(name), value)
        .map(|_| ())
        .map_err(message)
}

fn call(target: &JsValue, method: &str, arguments: &[JsValue]) -> Result<JsValue, String> {
    let function: Function = get(target, method)?.dyn_into().map_err(message)?;
    let arguments: Array = arguments.iter().collect();
    Reflect::apply(&function, target, &arguments).map_err(message)
}

async fn wait(promise: JsValue) -> Result<JsValue, String> {
    JsFuture::from(Promise::from(promise))
        .await
        .map_err(message)
}

fn message(value: JsValue) -> String {
    value
        .as_string()
        .or_else(|| Reflect::get(&value, &"message".into()).ok()?.as_string())
        .unwrap_or_else(|| "The browser refused.".to_owned())
}

/// The cache entry's address for a stored name: on the page's own origin,
/// under a path the server never serves.
fn package_request(name: &str) -> Result<String, String> {
    let origin = web_sys::window()
        .ok_or("no window")?
        .location()
        .origin()
        .map_err(message)?;
    Ok(format!("{origin}/.refmd-theme-store/{name}"))
}

async fn open_cache() -> Result<JsValue, String> {
    let caches = get(&js_sys::global(), "caches")?;
    wait(call(&caches, "open", &[JsValue::from_str(PACKAGE_CACHE)])?).await
}

async fn read_package(name: String) -> Result<Option<Vec<u8>>, String> {
    let cache = open_cache().await?;
    let response = wait(call(
        &cache,
        "match",
        &[JsValue::from_str(&package_request(&name)?)],
    )?)
    .await?;
    if response.is_undefined() || response.is_null() {
        return Ok(None);
    }
    let buffer = wait(call(&response, "arrayBuffer", &[])?).await?;
    Ok(Some(Uint8Array::new(&buffer).to_vec()))
}

async fn write_package(name: String, bytes: Vec<u8>) -> Result<(), String> {
    let cache = open_cache().await?;
    let class: Function = get(&js_sys::global(), "Response")?
        .dyn_into()
        .map_err(message)?;
    let body = Uint8Array::from(bytes.as_slice());
    let response = Reflect::construct(&class, &Array::of1(&body)).map_err(message)?;
    wait(call(
        &cache,
        "put",
        &[JsValue::from_str(&package_request(&name)?), response],
    )?)
    .await?;
    Ok(())
}

async fn remove_package(name: String) -> Result<(), String> {
    let cache = open_cache().await?;
    wait(call(
        &cache,
        "delete",
        &[JsValue::from_str(&package_request(&name)?)],
    )?)
    .await?;
    Ok(())
}

/// Lets the user pick a `.refmd-theme` file.
async fn pick_package() -> Result<Option<Vec<u8>>, String> {
    let document = get(&js_sys::global(), "document")?;
    let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
    set(&input, "type", &JsValue::from_str("file"))?;
    set(&input, "accept", &JsValue::from_str(".refmd-theme"))?;
    let chosen = Promise::new(&mut |resolve, _| {
        for event in ["change", "cancel"] {
            let resolve = resolve.clone();
            let listener = Closure::once_into_js(move || {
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
    JsFuture::from(chosen).await.map_err(message)?;
    let list = get(&input, "files")?;
    if get(&list, "length")?.as_f64().unwrap_or(0.0) < 1.0 {
        return Ok(None);
    }
    let file = call(&list, "item", &[JsValue::from(0)])?;
    if get(&file, "size")?.as_f64().unwrap_or(0.0) > MAX_PACKAGE as f64 {
        return Err(crate::i18n::tr("theme.invalid.too_large").to_string());
    }
    let buffer = wait(call(&file, "arrayBuffer", &[])?).await?;
    Ok(Some(Uint8Array::new(&buffer).to_vec()))
}

/// Downloads a package. The browser applies its own rules: the address must
/// allow the client's origin to read it (CORS), and the client sends no
/// credentials.
async fn download(address: String) -> Result<Vec<u8>, String> {
    let options = Object::new();
    set(&options, "credentials", &JsValue::from_str("omit"))?;
    set(&options, "redirect", &JsValue::from_str("follow"))?;
    let response = wait(call(
        &js_sys::global(),
        "fetch",
        &[JsValue::from_str(&address), options.into()],
    )?)
    .await?;
    let status = get(&response, "status")?.as_f64().unwrap_or(0.0) as u16;
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let buffer = wait(call(&response, "arrayBuffer", &[])?).await?;
    let bytes = Uint8Array::new(&buffer).to_vec();
    if bytes.len() > MAX_PACKAGE {
        return Err(crate::i18n::tr("theme.invalid.too_large").to_string());
    }
    Ok(bytes)
}

impl AppearanceHost for BrowserHost {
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

    fn read_package(&self, name: &str) -> LocalBoxFuture<'static, Option<Vec<u8>>> {
        let name = name.to_owned();
        Box::pin(async move { read_package(name).await.ok().flatten() })
    }

    fn write_package(
        &self,
        name: &str,
        bytes: Vec<u8>,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(write_package(name.to_owned(), bytes))
    }

    fn remove_package(&self, name: &str) {
        let name = name.to_owned();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = remove_package(name).await;
        });
    }

    fn pick_package(
        &self,
        _cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Option<Vec<u8>>, String>> {
        Box::pin(pick_package())
    }

    fn download(
        &self,
        address: &str,
        _cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Vec<u8>, String>> {
        Box::pin(download(address.to_owned()))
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
    Appearance::init(Rc::new(BrowserHost), opened_with_default_theme(), cx);
    Appearance::follow(window, cx);
}
