//! Browser Notification API and Web Push subscription helpers for the web
//! client.

/// Dispatches a Browser Notification when permission is granted and the tab is
/// hidden.
pub(crate) fn send_browser_notification(title: &str, body: &str) {
    use js_sys::{Array, Object, Reflect};
    use wasm_bindgen::{JsCast as _, JsValue};

    let Some(window) = web_sys::window() else {
        return;
    };
    let hidden = window
        .document()
        .and_then(|d| Reflect::get(&d, &JsValue::from_str("hidden")).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !hidden {
        return;
    }
    let Ok(ctor) = Reflect::get(&window, &JsValue::from_str("Notification")) else {
        return;
    };
    if ctor.is_undefined() || ctor.is_null() {
        return;
    }
    let permission = Reflect::get(&ctor, &JsValue::from_str("permission"))
        .ok()
        .and_then(|v| v.as_string());
    if permission.as_deref() != Some("granted") {
        return;
    }
    let Ok(func) = ctor.dyn_into::<js_sys::Function>() else {
        return;
    };
    let opts = Object::new();
    let _ = Reflect::set(&opts, &JsValue::from_str("body"), &JsValue::from_str(body));
    let _ = Reflect::set(
        &opts,
        &JsValue::from_str("icon"),
        &JsValue::from_str("/images/icon-192.png"),
    );
    let args = Array::of2(&JsValue::from_str(title), &opts.clone().into());
    if Reflect::construct(&func, &args).is_ok() {
        return;
    }
    // Android Chrome / PWA forbids `new Notification(...)` and requires
    // `ServiceWorkerRegistration.showNotification(...)`.
    let title = title.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let Ok(nav) = Reflect::get(&window, &JsValue::from_str("navigator")) else {
            return;
        };
        let Ok(sw) = Reflect::get(&nav, &JsValue::from_str("serviceWorker")) else {
            return;
        };
        let Ok(ready) = Reflect::get(&sw, &JsValue::from_str("ready")) else {
            return;
        };
        let Ok(reg) = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(ready)).await
        else {
            return;
        };
        if let Ok(show_fn) = Reflect::get(&reg, &JsValue::from_str("showNotification"))
            && let Ok(show_fn) = show_fn.dyn_into::<js_sys::Function>()
        {
            let _ = show_fn.call2(&reg, &JsValue::from_str(&title), &opts.into());
        }
    });
}

/// Requests browser Notification permission and, when VAPID Web Push is enabled
/// on the server, registers this browser's `PushSubscription` with
/// `POST /api/push/subscriptions`.
pub(crate) fn enable_web_push() {
    use base64ct::Encoding as _;
    use js_sys::{Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast as _, JsValue};
    use wasm_bindgen_futures::JsFuture;

    wasm_bindgen_futures::spawn_local(async move {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(ctor) = Reflect::get(&window, &JsValue::from_str("Notification")) else {
            return;
        };
        if let Ok(req_fn) = Reflect::get(&ctor, &JsValue::from_str("requestPermission"))
            && let Ok(func) = req_fn.dyn_into::<Function>()
            && let Ok(res) = func.call0(&ctor)
            && let Ok(promise) = res.dyn_into::<Promise>()
        {
            let Ok(perm) = JsFuture::from(promise).await else {
                return;
            };
            if perm.as_string().as_deref() != Some("granted") {
                return;
            }
        }
        let Ok(fetch_val) = Reflect::get(&window, &JsValue::from_str("fetch")) else {
            return;
        };
        let Ok(fetch_fn) = fetch_val.dyn_into::<Function>() else {
            return;
        };
        let Ok(resp_p) = fetch_fn.call1(&window, &JsValue::from_str("/api/push/vapid-key")) else {
            return;
        };
        let Ok(resp_p) = resp_p.dyn_into::<Promise>() else {
            return;
        };
        let Ok(resp) = JsFuture::from(resp_p).await else {
            return;
        };
        let Ok(json_fn) =
            Reflect::get(&resp, &JsValue::from_str("json")).and_then(|v| v.dyn_into::<Function>())
        else {
            return;
        };
        let Ok(json_p) = json_fn.call0(&resp).and_then(|v| v.dyn_into::<Promise>()) else {
            return;
        };
        let Ok(data) = JsFuture::from(json_p).await else {
            return;
        };
        let enabled = Reflect::get(&data, &JsValue::from_str("enabled"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let Some(vapid_b64) = Reflect::get(&data, &JsValue::from_str("public_key"))
            .ok()
            .and_then(|v| v.as_string())
            .filter(|s| enabled && !s.is_empty())
        else {
            return;
        };
        let Ok(key_bytes) = base64ct::Base64UrlUnpadded::decode_vec(&vapid_b64) else {
            return;
        };

        let sw_container = window.navigator().service_worker();
        let Ok(ready_p) = sw_container.ready() else {
            return;
        };
        let Ok(reg) = JsFuture::from(ready_p).await else {
            return;
        };
        let Ok(pm) = Reflect::get(&reg, &JsValue::from_str("pushManager")) else {
            return;
        };
        let Ok(sub_fn) = Reflect::get(&pm, &JsValue::from_str("subscribe"))
            .and_then(|v| v.dyn_into::<Function>())
        else {
            return;
        };
        let sub_opts = Object::new();
        let _ = Reflect::set(
            &sub_opts,
            &JsValue::from_str("userVisibleOnly"),
            &JsValue::from_bool(true),
        );
        let key_arr = Uint8Array::from(key_bytes.as_slice());
        let _ = Reflect::set(
            &sub_opts,
            &JsValue::from_str("applicationServerKey"),
            &key_arr.into(),
        );
        let Ok(sub_p) = sub_fn
            .call1(&pm, &sub_opts.into())
            .and_then(|v| v.dyn_into::<Promise>())
        else {
            return;
        };
        let Ok(sub) = JsFuture::from(sub_p).await else {
            return;
        };
        let Ok(json_str) = js_sys::JSON::stringify(&sub) else {
            return;
        };

        let init = Object::new();
        let _ = Reflect::set(
            &init,
            &JsValue::from_str("method"),
            &JsValue::from_str("POST"),
        );
        let _ = Reflect::set(
            &init,
            &JsValue::from_str("credentials"),
            &JsValue::from_str("same-origin"),
        );
        let headers = Object::new();
        let _ = Reflect::set(
            &headers,
            &JsValue::from_str("content-type"),
            &JsValue::from_str("application/json"),
        );
        let _ = Reflect::set(&init, &JsValue::from_str("headers"), &headers.into());
        let _ = Reflect::set(&init, &JsValue::from_str("body"), &json_str.into());
        let _ = fetch_fn.call2(
            &window,
            &JsValue::from_str("/api/push/subscriptions"),
            &init.into(),
        );
    });
}
