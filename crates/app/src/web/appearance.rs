//! Where the web client keeps each account's appearance (themes section 9):
//! scoped per account in the browser's local storage and cache storage so
//! signing out or switching accounts never leaks one account's theme or custom
//! packages into another.

use std::rc::Rc;

use futures::future::LocalBoxFuture;
use gpui_kit::*;
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::shared::appearance::{Appearance, AppearanceHost, NoStorage};
use crate::shared::theme_package::MAX_PACKAGE;

/// The query parameter that opens the client with the default theme
/// (themes section 8).
const DEFAULT_THEME_QUERY: (&str, &str) = ("theme", "default");

/// Legacy unscoped cache name cleaned up on sign-out.
const LEGACY_PACKAGE_CACHE: &str = "refmd-themes";

/// Prefix for per-account theme package caches.
const PACKAGE_CACHE_PREFIX: &str = "refmd-themes-";

struct BrowserHost {
    scope: String,
}

impl BrowserHost {
    fn for_account(account: &str) -> Self {
        Self {
            scope: account.to_owned(),
        }
    }

    fn key(&self, name: &str) -> String {
        format!("refmd.appearance.{}.{name}", self.scope)
    }

    fn cache_name(&self) -> String {
        format!("{PACKAGE_CACHE_PREFIX}{}", self.scope)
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

async fn open_cache(cache_name: &str) -> Result<JsValue, String> {
    let caches = get(&js_sys::global(), "caches")?;
    wait(call(&caches, "open", &[JsValue::from_str(cache_name)])?).await
}

async fn delete_cache(cache_name: &str) -> Result<(), String> {
    let caches = get(&js_sys::global(), "caches")?;
    wait(call(&caches, "delete", &[JsValue::from_str(cache_name)])?).await?;
    Ok(())
}

async fn read_package(cache_name: String, name: String) -> Result<Option<Vec<u8>>, String> {
    let cache = open_cache(&cache_name).await?;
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

async fn write_package(cache_name: String, name: String, bytes: Vec<u8>) -> Result<(), String> {
    let cache = open_cache(&cache_name).await?;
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

async fn remove_package(cache_name: String, name: String) -> Result<(), String> {
    let cache = open_cache(&cache_name).await?;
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
        let text = Self::storage()?.get_item(&self.key(name)).ok().flatten()?;
        Some(text.into_bytes())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let text = std::str::from_utf8(bytes).map_err(|_| "not text".to_owned())?;
        Self::storage()
            .ok_or("no local storage")?
            .set_item(&self.key(name), text)
            .map_err(|_| "the browser refused to store it".to_owned())
    }

    fn remove(&self, name: &str) {
        if let Some(storage) = Self::storage() {
            let _ = storage.remove_item(&self.key(name));
        }
    }

    fn read_package(&self, name: &str) -> LocalBoxFuture<'static, Option<Vec<u8>>> {
        let cache = self.cache_name();
        let name = name.to_owned();
        Box::pin(async move { read_package(cache, name).await.ok().flatten() })
    }

    fn write_package(
        &self,
        name: &str,
        bytes: Vec<u8>,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        let cache = self.cache_name();
        Box::pin(write_package(cache, name.to_owned(), bytes))
    }

    fn remove_package(&self, name: &str) {
        let cache = self.cache_name();
        let name = name.to_owned();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = remove_package(cache, name).await;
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

/// Initializes the web client with the built-in default theme until an account
/// is active, so no previous account's theme leaks onto the sign-in screen.
pub fn init(window: &mut Window, cx: &mut App) {
    Appearance::init(Rc::new(NoStorage), opened_with_default_theme(), cx);
    Appearance::follow(window, cx);
}

/// Loads `account`'s isolated appearance settings and theme packages.
pub fn activate_account(account: &str, window: &mut Window, cx: &mut App) {
    Appearance::switch_host(Rc::new(BrowserHost::for_account(account)), Some(window), cx);
}

/// Deletes `account`'s appearance record and theme package cache from this
/// browser (used on explicit sign-out or device revocation).
pub async fn clear_account(account: &str) {
    if let Some(storage) = BrowserHost::storage() {
        let prefix = format!("refmd.appearance.{account}.");
        let len = storage.length().unwrap_or(0);
        let mut to_remove = Vec::new();
        for index in 0..len {
            if let Ok(Some(key)) = storage.key(index)
                && (key.starts_with(&prefix) || key == "refmd.appearance.appearance.json")
            {
                to_remove.push(key);
            }
        }
        for key in to_remove {
            let _ = storage.remove_item(&key);
        }
    }
    let _ = delete_cache(&format!("{PACKAGE_CACHE_PREFIX}{account}")).await;
    let _ = delete_cache(LEGACY_PACKAGE_CACHE).await;
}

thread_local! {
    static LAST_THEME_COLOR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Syncs `<meta name="theme-color">` and the document/body background color to
/// match the active RefMD theme's chrome color (`sidebar`), so iOS Safari and
/// mobile PWA safe areas blend seamlessly with the top and bottom bars.
pub fn sync_browser_theme_color(color: gpui_kit::Hsla) {
    let rgb = color.to_rgb();
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        (rgb.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let unchanged = LAST_THEME_COLOR.with(|last| {
        let mut slot = last.borrow_mut();
        if slot.as_deref() == Some(hex.as_str()) {
            true
        } else {
            *slot = Some(hex.clone());
            false
        }
    });
    if unchanged {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    if let Ok(Some(meta)) = document.query_selector(r#"meta[name="theme-color"]"#) {
        let _ = meta.set_attribute("content", &hex);
    }
    if let Some(root) = document.document_element()
        && let Ok(html) = root.dyn_into::<web_sys::HtmlElement>()
    {
        let _ = html.style().set_property("background-color", &hex);
    }
    if let Some(body) = document.body() {
        let _ = body.style().set_property("background-color", &hex);
    }
}
