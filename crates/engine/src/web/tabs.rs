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

/// The lock and channel name; the store holds every account of the origin.
const NAME: &str = "refmd-store";
/// The message that asks the holder to release the store.
const RELEASE: &str = "release";

thread_local! {
    /// Resolves the promise that holds the lock.
    static HELD: RefCell<Option<Function>> = const { RefCell::new(None) };
    static CHANNEL: RefCell<Option<JsValue>> = const { RefCell::new(None) };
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
