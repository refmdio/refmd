//! One browser tab at a time opens the store (docs/storage.md, section 3).
//!
//! Synchronous access handles are exclusive, so the worker holds an exclusive
//! Web Lock while the store is open. A worker of another tab can ask the
//! holder, over a broadcast channel, to release it.

use std::cell::RefCell;

use js_sys::{Function, Object, Promise, Reflect};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::keys::describe;

/// The lock name for the single leader worker that owns the OPFS store.
const NAME: &str = "refmd-store";
/// The shared broadcast channel for leader announcements, tab registration,
/// and worker-to-tab event broadcasts.
pub const BUS_CHANNEL: &str = "refmd-store-bus";
/// Prefix for per-tab RPC broadcast channels (`refmd-store-tab:<tab_id>`).
pub const TAB_CHANNEL_PREFIX: &str = "refmd-store-tab:";
/// Prefix for per-tab liveness Web Locks (`refmd-tab-close:<tab_id>`).
pub const TAB_CLOSE_LOCK_PREFIX: &str = "refmd-tab-close:";
/// The message that asks the holder to release the store (legacy single-tab).
const RELEASE: &str = "release";

thread_local! {
    /// Resolves the promise that holds the lock.
    static HELD: RefCell<Option<Function>> = const { RefCell::new(None) };
    static CHANNEL: RefCell<Option<JsValue>> = const { RefCell::new(None) };
    static BUS: RefCell<Option<JsValue>> = const { RefCell::new(None) };
}

fn locks() -> Result<JsValue, String> {
    let navigator =
        Reflect::get(&js_sys::global(), &"navigator".into()).map_err(|error| describe(&error))?;
    let locks = Reflect::get(&navigator, &"locks".into()).map_err(|error| describe(&error))?;
    if locks.is_undefined() {
        return Err("this browser does not support Web Locks".into());
    }
    Ok(locks)
}

/// Whether this worker holds the store.
pub fn held() -> bool {
    HELD.with(|held| held.borrow().is_some())
}

/// Acquires the store's lock. If `wait` is false and another tab holds it,
/// returns `false` at once.
pub async fn acquire(wait: bool) -> Result<bool, String> {
    if held() {
        return Ok(true);
    }
    let locks = locks()?;
    let options = Object::new();
    Reflect::set(&options, &"mode".into(), &"exclusive".into())
        .map_err(|error| describe(&error))?;
    if !wait {
        Reflect::set(&options, &"ifAvailable".into(), &JsValue::TRUE)
            .map_err(|error| describe(&error))?;
    }
    // The callback reports whether the lock was granted, and keeps it until
    // `release` resolves the promise it returns.
    let (granted, granted_resolve) = {
        let mut resolve = None;
        let promise = Promise::new(&mut |done, _| resolve = Some(done));
        (promise, resolve.expect("executor runs at once"))
    };
    let callback = Closure::once_into_js(move |lock: JsValue| -> JsValue {
        if lock.is_null() {
            let _ = granted_resolve.call1(&JsValue::NULL, &JsValue::FALSE);
            return JsValue::UNDEFINED;
        }
        let holder = Promise::new(&mut |release, _| {
            HELD.with(|held| *held.borrow_mut() = Some(release));
        });
        let _ = granted_resolve.call1(&JsValue::NULL, &JsValue::TRUE);
        holder.into()
    });
    let request: Function = Reflect::get(&locks, &"request".into())
        .map_err(|error| describe(&error))?
        .dyn_into()
        .map_err(|_| "Web Locks are not callable".to_owned())?;
    // The returned promise settles only when the lock is released.
    let _ = request
        .call3(&locks, &NAME.into(), &options, &callback)
        .map_err(|error| describe(&error))?;
    let granted = JsFuture::from(granted)
        .await
        .map_err(|error| describe(&error))?;
    Ok(granted.as_bool() == Some(true))
}

/// Releases the store's lock.
pub fn release() {
    if let Some(release) = HELD.with(|held| held.borrow_mut().take()) {
        let _ = release.call0(&JsValue::NULL);
    }
}

fn channel() -> Result<JsValue, String> {
    if let Some(channel) = CHANNEL.with(|channel| channel.borrow().clone()) {
        return Ok(channel);
    }
    let constructor: Function = Reflect::get(&js_sys::global(), &"BroadcastChannel".into())
        .map_err(|error| describe(&error))?
        .dyn_into()
        .map_err(|_| "this browser does not support broadcast channels".to_owned())?;
    let channel = Reflect::construct(&constructor, &js_sys::Array::of1(&NAME.into()))
        .map_err(|error| describe(&error))?;
    CHANNEL.with(|slot| *slot.borrow_mut() = Some(channel.clone()));
    Ok(channel)
}

/// Calls `on_release` when another tab asks for the store while this worker
/// holds it.
pub fn listen(on_release: impl Fn() + 'static) -> Result<(), String> {
    let channel = channel()?;
    let handler = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        let data = Reflect::get(&event, &"data".into())
            .ok()
            .and_then(|data| data.as_string());
        if data.as_deref() == Some(RELEASE) && held() {
            on_release();
        }
    });
    Reflect::set(&channel, &"onmessage".into(), handler.as_ref())
        .map_err(|error| describe(&error))?;
    handler.forget();
    Ok(())
}

/// Asks the tab that holds the store to release it.
pub fn request_release() -> Result<(), String> {
    let channel = channel()?;
    let post: Function = Reflect::get(&channel, &"postMessage".into())
        .map_err(|error| describe(&error))?
        .dyn_into()
        .map_err(|_| "broadcast channels are not callable".to_owned())?;
    post.call1(&channel, &RELEASE.into())
        .map(|_| ())
        .map_err(|error| describe(&error))
}

/// Opens a new `BroadcastChannel` named `name`.
pub fn open_channel(name: &str) -> Result<JsValue, String> {
    let constructor: Function = Reflect::get(&js_sys::global(), &"BroadcastChannel".into())
        .map_err(|error| describe(&error))?
        .dyn_into()
        .map_err(|_| "this browser does not support broadcast channels".to_owned())?;
    Reflect::construct(&constructor, &js_sys::Array::of1(&name.into()))
        .map_err(|error| describe(&error))
}

/// Returns the shared multi-tab bus `BroadcastChannel` (`refmd-store-bus`).
pub fn bus_channel() -> Result<JsValue, String> {
    if let Some(bus) = BUS.with(|bus| bus.borrow().clone()) {
        return Ok(bus);
    }
    let bus = open_channel(BUS_CHANNEL)?;
    BUS.with(|slot| *slot.borrow_mut() = Some(bus.clone()));
    Ok(bus)
}

/// Posts a string message to `channel`.
pub fn post_channel(channel: &JsValue, text: &str) {
    if let Ok(post) = Reflect::get(channel, &"postMessage".into())
        && let Ok(post) = post.dyn_into::<Function>()
    {
        let _ = post.call1(channel, &JsValue::from_str(text));
    }
}

/// Closes a `BroadcastChannel`.
pub fn close_channel(channel: &JsValue) {
    if let Ok(close) = Reflect::get(channel, &"close".into())
        && let Ok(close) = close.dyn_into::<Function>()
    {
        let _ = close.call0(channel);
    }
}

/// Registers an `onmessage` callback on `channel`, returning the closure so
/// the caller can keep it alive until the channel is closed.
pub fn on_channel_message(
    channel: &JsValue,
    handler: impl Fn(String) + 'static,
) -> Result<Closure<dyn FnMut(JsValue)>, String> {
    let closure = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        if let Some(text) = Reflect::get(&event, &"data".into())
            .ok()
            .and_then(|data| data.as_string())
        {
            handler(text);
        }
    });
    Reflect::set(channel, &"onmessage".into(), closure.as_ref())
        .map_err(|error| describe(&error))?;
    Ok(closure)
}

/// Returns the per-tab RPC `BroadcastChannel` name for `tab_id`.
pub fn tab_channel_name(tab_id: &str) -> String {
    format!("{TAB_CHANNEL_PREFIX}{tab_id}")
}

/// Watches `tab_id`'s liveness lock (`refmd-tab-close:<tab_id>`). Once the tab
/// closes (or drops its bridge) and releases the lock, `on_close` runs.
pub fn watch_tab_close(tab_id: &str, on_close: impl FnOnce() + 'static) -> Result<(), String> {
    let locks = locks()?;
    let request: Function = Reflect::get(&locks, &"request".into())
        .map_err(|error| describe(&error))?
        .dyn_into()
        .map_err(|_| "Web Locks are not callable".to_owned())?;
    let lock_name = format!("{TAB_CLOSE_LOCK_PREFIX}{tab_id}");
    let callback = Closure::once_into_js(move |_lock: JsValue| {
        on_close();
    });
    let _ = request
        .call2(&locks, &JsValue::from_str(&lock_name), &callback)
        .map_err(|error| describe(&error))?;
    Ok(())
}
