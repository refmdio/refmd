//! Web Neovim WASI runner: spawns the dedicated `nvim` worker with a
//! `SharedArrayBuffer` stdin ring and bridges MessagePack-RPC to
//! [`crate::shared::nvim::NvimBridge`].

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::{Atomics, Int32Array, Object, Reflect, SharedArrayBuffer, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

use crate::shared::nvim::msgpack::decode_nvim_rpc_one;
use crate::shared::nvim::protocol::{self, BOOTSTRAP_LUA, RpcMessage};
use crate::shared::nvim::{NvimBridge, NvimConfig, NvimEvent, NvimRuntime};

const WORKER: &str = "nvim";
const RING_HEADER: usize = 16;
const RING_SIZE: usize = 256 * 1024;

struct Shared {
    bridge: NvimBridge,
    buf: Vec<u8>,
    bootstrap_id: u64,
    ready_sent: bool,
    events: VecDeque<NvimEvent>,
    wakers: Vec<futures::channel::mpsc::UnboundedSender<()>>,
}

impl Shared {
    fn wake(&mut self) {
        self.wakers.retain(|tx| tx.unbounded_send(()).is_ok());
    }
}

/// Handle to a running Neovim WASI Web Worker.
pub struct WebNvim {
    _worker: Worker,
    ring_ctrl: Int32Array,
    ring_data: Uint8Array,
    ring_cap: usize,
    shared: Rc<RefCell<Shared>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
}

impl Drop for WebNvim {
    fn drop(&mut self) {
        let _ = Atomics::store(&self.ring_ctrl, 2, 1);
        let _ = Atomics::add(&self.ring_ctrl, 3, 1);
        let _ = Atomics::notify(&self.ring_ctrl, 3);
        self._worker.set_onmessage(None);
        self._worker.terminate();
    }
}

impl WebNvim {
    /// Starts the `nvim` worker and boots `nvim-opt.wasm` with optional user
    /// `init.lua` and Pure Lua plugins.
    pub fn start(config: NvimConfig) -> Result<Self, String> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(&super::bridge::worker_url(WORKER)?, &options)
            .map_err(|error| format!("{error:?}"))?;

        let sab = SharedArrayBuffer::new((RING_HEADER + RING_SIZE) as u32);
        let ring_ctrl = Int32Array::new(&sab);
        let ring_data =
            Uint8Array::new_with_byte_offset_and_length(&sab, RING_HEADER as u32, RING_SIZE as u32);

        let mut bridge = NvimBridge::new();
        let id1 = bridge.next_id();
        let id2 = bridge.next_id();
        let user_cfg_id = (!config.is_empty()).then(|| bridge.next_id());
        let bootstrap_id = user_cfg_id.unwrap_or(id2);

        let shared = Rc::new(RefCell::new(Shared {
            bridge,
            buf: Vec::new(),
            bootstrap_id,
            ready_sent: false,
            events: VecDeque::new(),
            wakers: Vec::new(),
        }));

        let sab_for_boot = sab.clone();
        let worker_for_boot = worker.clone();
        let state = shared.clone();
        let ring_ctrl_cb = ring_ctrl.clone();
        let ring_data_cb = ring_data.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            let kind = Reflect::get(&data, &"type".into())
                .ok()
                .and_then(|v| v.as_string());
            match kind.as_deref() {
                Some("worker_ready") => {
                    let boot = Object::new();
                    let _ = Reflect::set(&boot, &"type".into(), &"boot".into());
                    let _ = Reflect::set(&boot, &"sab".into(), &sab_for_boot);
                    let _ = worker_for_boot.post_message(&boot);
                }
                Some("rpc") => {
                    let Ok(val) = Reflect::get(&data, &"data".into()) else {
                        return;
                    };
                    let Ok(arr) = val.dyn_into::<Uint8Array>() else {
                        return;
                    };
                    let mut st = state.borrow_mut();
                    let old_len = st.buf.len();
                    st.buf.resize(old_len + arr.length() as usize, 0);
                    arr.copy_to(&mut st.buf[old_len..]);
                    let mut offset = 0usize;
                    loop {
                        match decode_nvim_rpc_one(&st.buf[offset..]) {
                            Ok(Some((maybe_val, consumed))) => {
                                offset += consumed;
                                if let Some(val) = maybe_val
                                    && let Ok(rpc) = RpcMessage::from_value(val)
                                {
                                    let is_bootstrap_done = matches!(
                                        &rpc,
                                        RpcMessage::Response { msgid, .. } if *msgid == st.bootstrap_id
                                    );
                                    let events = st.bridge.handle_rpc(rpc);
                                    for ev in events {
                                        if let NvimEvent::DisplayMotionRequest(ref req) = ev {
                                            st.wakers.retain(|tx| !tx.is_closed());
                                            if st.wakers.is_empty() {
                                                let frame =
                                                    NvimBridge::encode_display_motion_response(
                                                        req.msgid, None,
                                                    );
                                                write_stdin_ring(
                                                    &ring_ctrl_cb,
                                                    &ring_data_cb,
                                                    RING_SIZE,
                                                    &frame,
                                                );
                                                continue;
                                            }
                                        }
                                        st.events.push_back(ev);
                                    }
                                    if is_bootstrap_done && !st.ready_sent {
                                        st.ready_sent = true;
                                        st.events.push_back(NvimEvent::Ready);
                                    }
                                }
                            }
                            Ok(None) => break,
                            Err(err) => {
                                st.events.push_back(NvimEvent::Error(err));
                                st.buf.clear();
                                offset = 0;
                                break;
                            }
                        }
                    }
                    if offset > 0 {
                        st.buf.drain(..offset);
                    }
                    if !st.events.is_empty() {
                        st.wake();
                    }
                }
                Some("error") => {
                    let msg = Reflect::get(&data, &"message".into())
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_else(|| "Neovim worker error".into());
                    let mut st = state.borrow_mut();
                    st.events.push_back(NvimEvent::Error(msg));
                    st.wake();
                }
                _ => {}
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let instance = Self {
            _worker: worker,
            ring_ctrl,
            ring_data,
            ring_cap: RING_SIZE,
            shared,
            _on_message: on_message,
        };
        instance.write_stdin(&protocol::encode_ui_attach(id1, 120, 40));
        instance.write_stdin(&protocol::encode_exec_lua(id2, BOOTSTRAP_LUA, Vec::new()));
        if let Some(id3) = user_cfg_id {
            let plugins = config.flattened_modules();
            instance.write_stdin(&protocol::encode_load_user_config(
                id3,
                &config.init_lua,
                &plugins,
            ));
        }
        Ok(instance)
    }

    fn write_stdin(&self, bytes: &[u8]) {
        write_stdin_ring(&self.ring_ctrl, &self.ring_data, self.ring_cap, bytes);
    }
}

fn write_stdin_ring(ring_ctrl: &Int32Array, ring_data: &Uint8Array, ring_cap: usize, bytes: &[u8]) {
    if bytes.is_empty() || ring_cap == 0 {
        return;
    }
    let tail = Atomics::load(ring_ctrl, 1).unwrap_or(0) as usize;
    let first = bytes.len().min(ring_cap - tail);
    ring_data
        .subarray(tail as u32, (tail + first) as u32)
        .copy_from(&bytes[..first]);
    if bytes.len() > first {
        let rem = bytes.len() - first;
        ring_data.subarray(0, rem as u32).copy_from(&bytes[first..]);
    }
    let new_tail = (tail + bytes.len()) % ring_cap;
    let _ = Atomics::store(ring_ctrl, 1, new_tail as i32);
    let _ = Atomics::add(ring_ctrl, 3, 1);
    let _ = Atomics::notify(ring_ctrl, 3);
}

impl NvimRuntime for WebNvim {
    fn is_ready(&self) -> bool {
        self.shared.borrow().ready_sent
    }

    fn send_input(&self, keys: &str) {
        self.write_stdin(&protocol::encode_input(keys));
    }

    fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        if let Some(frame) = self
            .shared
            .borrow_mut()
            .bridge
            .push_document_text(text, cursor)
        {
            self.write_stdin(&frame);
        }
    }

    fn switch_document(&self, doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        if let Some(frame) = self
            .shared
            .borrow_mut()
            .bridge
            .push_switch_document(doc_key, text, cursor)
        {
            self.write_stdin(&frame);
        }
    }

    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        if let Some(frame) = self
            .shared
            .borrow_mut()
            .bridge
            .push_document_text_with_input(text, cursor, Some(keys))
        {
            self.write_stdin(&frame);
        }
    }

    fn set_cursor(&self, line: usize, col: usize) {
        let frame = self.shared.borrow_mut().bridge.push_cursor(line, col);
        self.write_stdin(&frame);
    }

    fn set_clipboard(&self, text: &str, keys: Option<&str>) {
        let frame = self.shared.borrow_mut().bridge.push_clipboard(text, keys);
        self.write_stdin(&frame);
    }

    fn respond_display_motion(&self, msgid: u64, target: Option<(usize, usize)>) {
        let frame = NvimBridge::encode_display_motion_response(msgid, target);
        self.write_stdin(&frame);
    }

    fn set_viewport(&self, cols: u64, rows: u64, has_display_lines: bool) {
        let frame = self
            .shared
            .borrow_mut()
            .bridge
            .push_viewport(cols, rows, has_display_lines);
        if let Some(frame) = frame {
            self.write_stdin(&frame);
        }
    }

    fn drain_events(&self) -> Vec<NvimEvent> {
        self.shared.borrow_mut().events.drain(..).collect()
    }

    fn subscribe_wake(&self) -> futures::channel::mpsc::UnboundedReceiver<()> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let mut st = self.shared.borrow_mut();
        if !st.events.is_empty() {
            let _ = tx.unbounded_send(());
        }
        st.wakers.push(tx);
        rx
    }
}
