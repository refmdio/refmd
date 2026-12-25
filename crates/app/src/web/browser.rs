//! Browser platform helpers, History API `popstate` routing, and drag-and-drop listeners.

use super::*;

/// Whether the browser runs on macOS (or iPadOS), whose shortcuts use the
/// Command key.
pub fn on_mac() -> bool {
    web_sys::window()
        .map(|window| window.navigator())
        .and_then(|navigator| {
            navigator
                .platform()
                .ok()
                .or_else(|| navigator.user_agent().ok())
        })
        .is_some_and(|platform| platform.contains("Mac") || platform.contains("iP"))
}

impl WebShell {
    /// Removes per-session `window` event listeners (`popstate`, `storage`, and
    /// `dragenter`/`dragover`/`dragleave`/`drop`) and drops their captured
    /// `Entity<Workbench>` tasks so the previous workbench and `Bridge` release
    /// immediately on sign-out, account switch, or BFCache `pageshow` recovery.
    pub(super) fn teardown_browser_listeners(&mut self) {
        use wasm_bindgen::JsCast as _;
        let browser = web_sys::window();
        if let Some((old_closure, _)) = self._popstate.take()
            && let Some(ref browser) = browser
        {
            let _ = browser.remove_event_listener_with_callback(
                "popstate",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        if let Some((old_closure, _)) = self._storage_sync.take()
            && let Some(ref browser) = browser
        {
            let _ = browser.remove_event_listener_with_callback(
                "storage",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        if let Some((old_enter, old_over, old_leave, old_drop, _)) = self._file_drop.take()
            && let Some(ref browser) = browser
        {
            let _ = browser.remove_event_listener_with_callback(
                "dragenter",
                old_enter.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("dragover", old_over.as_ref().unchecked_ref());
            let _ = browser.remove_event_listener_with_callback(
                "dragleave",
                old_leave.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("drop", old_drop.as_ref().unchecked_ref());
        }
        self.file_dragging = false;
    }

    /// Recovers the worker connection when the browser restores this page from
    /// BFCache (`pageshow` after `pagehide` shut down the old `Bridge`).
    pub(super) fn install_pageshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use futures::StreamExt as _;
        use wasm_bindgen::JsCast as _;
        if let Some((old_closure, _)) = self._pageshow.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "pageshow",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        let Some(browser) = web_sys::window() else {
            return;
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |_: web_sys::Event| {
                let _ = tx.unbounded_send(());
            },
        );
        if browser
            .add_event_listener_with_callback("pageshow", closure.as_ref().unchecked_ref())
            .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while rx.next().await.is_some() {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.recover_after_pageshow(window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self._pageshow = Some((closure, task));
    }

    fn recover_after_pageshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needs_restart = self.bridge.as_ref().is_some_and(|b| b.is_shutdown());
        if !needs_restart {
            return;
        }
        let _ = self.teardown_session(window, cx);
        self.bridge = None;
        let is_guest_link = bridge::current_pathname().starts_with("/s/");
        self.opening_state = if is_guest_link {
            crate::shared::opening::OpeningState::for_notes()
        } else {
            crate::shared::opening::OpeningState::for_sign_in_check()
        };
        let started = if is_guest_link {
            Bridge::start_direct()
        } else {
            Bridge::start()
        };
        match started {
            Ok(bridge) => {
                self.listen(&bridge, window, cx);
                self.bridge = Some(bridge);
                self.start(window, cx);
            }
            Err(error) => {
                self.screen = Screen::Failed(tr_with("web.engine_failed", &[("error", &error)]));
                cx.notify();
            }
        }
    }

    pub(super) fn install_popstate(
        &mut self,
        workbench: Entity<Workbench<WebBackend<Bridge>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use wasm_bindgen::JsCast as _;
        if let Some((old_closure, _)) = self._popstate.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "popstate",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        let Some(browser) = web_sys::window() else {
            return;
        };
        use futures::StreamExt as _;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |_: web_sys::Event| {
                let _ = tx.unbounded_send(());
            },
        );
        if browser
            .add_event_listener_with_callback("popstate", closure.as_ref().unchecked_ref())
            .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |_, cx| {
            while rx.next().await.is_some() {
                let Some(route) =
                    crate::shared::workbench::AppRoute::from_path(&bridge::current_pathname())
                else {
                    continue;
                };
                if cx
                    .update(|window, cx| {
                        workbench.update(cx, |workbench, cx| {
                            workbench.navigate_route(route, window, cx);
                        });
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self._popstate = Some((closure, task));
    }

    /// Listens to cross-tab `localStorage` changes so theme, language,
    /// temporary notes, and plugin state changes made in one browser tab apply
    /// live in all other open tabs.
    pub(super) fn install_storage_sync(
        &mut self,
        workbench: Entity<Workbench<WebBackend<Bridge>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use futures::StreamExt as _;
        use wasm_bindgen::JsCast as _;
        if let Some((old_closure, _)) = self._storage_sync.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "storage",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        let Some(browser) = web_sys::window() else {
            return;
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<String>();
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |event: web_sys::Event| {
                if let Ok(key) =
                    js_sys::Reflect::get(&event, &wasm_bindgen::JsValue::from_str("key"))
                    && let Some(key) = key.as_string()
                {
                    let _ = tx.unbounded_send(key);
                }
            },
        );
        if browser
            .add_event_listener_with_callback("storage", closure.as_ref().unchecked_ref())
            .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(key) = rx.next().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        if key == "refmd.language" {
                            let before = crate::i18n::current();
                            apply_language();
                            let after = crate::i18n::current();
                            if after != before {
                                fonts::interface_language_changed(after, cx);
                                cx.refresh_windows();
                            }
                        } else if key == "refmd.sync.scratch" {
                            workbench.update(cx, |wb, cx| wb.reload_scratch(cx));
                        } else if key == plugins::PLUGIN_SYNC_KEY {
                            this.reload_plugins_into(&workbench, cx);
                        } else if let Some(account) = this.active_account.clone()
                            && key.starts_with(&format!("refmd.appearance.{account}."))
                        {
                            appearance::activate_account(&account, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self._storage_sync = Some((closure, task));
    }

    pub(super) fn install_file_drop(
        &mut self,
        workbench: Entity<Workbench<WebBackend<Bridge>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use futures::StreamExt as _;
        use std::cell::Cell;
        use wasm_bindgen::JsCast as _;
        if let Some((old_enter, old_over, old_leave, old_drop, _)) = self._file_drop.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "dragenter",
                old_enter.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("dragover", old_over.as_ref().unchecked_ref());
            let _ = browser.remove_event_listener_with_callback(
                "dragleave",
                old_leave.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("drop", old_drop.as_ref().unchecked_ref());
        }
        self.file_dragging = false;
        let Some(browser) = web_sys::window() else {
            return;
        };
        let has_files = |event: &web_sys::DragEvent| -> bool {
            event
                .data_transfer()
                .map(|dt| {
                    dt.types()
                        .iter()
                        .any(|t| t.as_string().as_deref() == Some("Files"))
                })
                .unwrap_or(false)
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<FileDropEvent>();
        let depth = Rc::new(Cell::new(0i32));

        let tx_enter = tx.clone();
        let depth_enter = depth.clone();
        let on_dragenter = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                if !has_files(&event) {
                    return;
                }
                event.prevent_default();
                let next = depth_enter.get().saturating_add(1);
                depth_enter.set(next);
                if next == 1 {
                    let _ = tx_enter.unbounded_send(FileDropEvent::Dragging(true));
                }
            },
        );

        let on_dragover = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                if has_files(&event) {
                    event.prevent_default();
                    if let Some(dt) = event.data_transfer() {
                        dt.set_drop_effect("copy");
                    }
                }
            },
        );

        let tx_leave = tx.clone();
        let depth_leave = depth.clone();
        let on_dragleave = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |_event: web_sys::DragEvent| {
                let current = depth_leave.get();
                if current <= 1 {
                    depth_leave.set(0);
                    if current > 0 {
                        let _ = tx_leave.unbounded_send(FileDropEvent::Dragging(false));
                    }
                } else {
                    depth_leave.set(current - 1);
                }
            },
        );

        let depth_drop = depth.clone();
        let on_drop = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                depth_drop.set(0);
                let _ = tx.unbounded_send(FileDropEvent::Dragging(false));
                let Some(files) = event.data_transfer().and_then(|dt| dt.files()) else {
                    return;
                };
                if files.length() == 0 {
                    return;
                }
                event.prevent_default();
                let mut list = Vec::with_capacity(files.length() as usize);
                for i in 0..files.length() {
                    if let Some(file) = files.get(i) {
                        list.push(file);
                    }
                }
                let tx = tx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let mut loaded = Vec::with_capacity(list.len());
                    for file in list {
                        let name = file.name();
                        if let Ok(buf) =
                            wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await
                        {
                            let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                            loaded.push((name, bytes));
                        }
                    }
                    if !loaded.is_empty() {
                        let _ = tx.unbounded_send(FileDropEvent::Dropped(loaded));
                    }
                });
            },
        );

        if browser
            .add_event_listener_with_callback("dragenter", on_dragenter.as_ref().unchecked_ref())
            .is_err()
            || browser
                .add_event_listener_with_callback("dragover", on_dragover.as_ref().unchecked_ref())
                .is_err()
            || browser
                .add_event_listener_with_callback(
                    "dragleave",
                    on_dragleave.as_ref().unchecked_ref(),
                )
                .is_err()
            || browser
                .add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref())
                .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = rx.next().await {
                match event {
                    FileDropEvent::Dragging(active) => {
                        let handled_by_plugin = cx
                            .update(|_, cx| {
                                workbench.update(cx, |wb, cx| wb.set_file_drop_active(active, cx))
                            })
                            .unwrap_or(false);
                        let show_overlay = active && !handled_by_plugin;
                        if this
                            .update(cx, |this, cx| {
                                if this.file_dragging != show_overlay {
                                    this.file_dragging = show_overlay;
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    FileDropEvent::Dropped(files) => {
                        if cx
                            .update(|window, cx| {
                                workbench.update(cx, |workbench, cx| {
                                    workbench.set_file_drop_active(false, cx);
                                    workbench.attach_dropped_bytes(files, window, cx);
                                });
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        self._file_drop = Some((on_dragenter, on_dragover, on_dragleave, on_drop, task));
    }
}

/// Broadcasts a `localStorage` timestamp so sibling browser tabs reload
/// device-local temporary notes.
pub(crate) fn notify_scratch_saved() {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(
            "refmd.sync.scratch",
            &crate::shared::text::now_millis().to_string(),
        );
    }
}

pub(super) const FETCH_TIMEOUT_MS: i32 = 15_000;

/// RAII `AbortController` + `setTimeout` guard that aborts a stalled browser
/// `fetch` after `timeout_ms` and always clears its timer on drop.
pub(super) struct FetchTimeout {
    signal: web_sys::AbortSignal,
    timeout_id: Option<i32>,
    _closure: wasm_bindgen::closure::Closure<dyn FnMut()>,
}

impl FetchTimeout {
    pub(super) fn new(
        window: &web_sys::Window,
        timeout_ms: i32,
    ) -> Result<Self, wasm_bindgen::JsValue> {
        use wasm_bindgen::JsCast as _;
        let controller = web_sys::AbortController::new()?;
        let signal = controller.signal();
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
            controller.abort();
        });
        let id = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            closure.as_ref().unchecked_ref(),
            timeout_ms,
        )?;
        Ok(Self {
            signal,
            timeout_id: Some(id),
            _closure: closure,
        })
    }

    pub(super) fn signal(&self) -> &web_sys::AbortSignal {
        &self.signal
    }
}

impl Drop for FetchTimeout {
    fn drop(&mut self) {
        if let Some(id) = self.timeout_id.take()
            && let Some(window) = web_sys::window()
        {
            window.clear_timeout_with_handle(id);
        }
    }
}
