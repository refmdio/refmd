//! Headless GPUI `DocumentEditor` + real `DesktopNvim` (`nvim-opt.wasm`)
//! integration tests for RefMD's embedded Neovim mode.
//!
//! Unlike `nvim_tests.rs` (which drives `DesktopNvim` directly), every test here
//! drives the actual RefMD `DocumentEditor` inside a GPUI `Window`:
//! - Normal/Visual/Command keys flow through `DocumentEditor::handle_nvim_key`.
//! - Insert-mode typing, `<Enter>`, `<Backspace>`, and IME commits flow through
//!   GPUI's `EditorState` (`body`), then flush to Neovim on `<Esc>` / `<C-*>`.
//! - Auto-save (`SAVE_DELAY`) and backend `refresh()` / `merge_text()` races
//!   run against the live editor.
//! - Every assertion checks BOTH GPUI `body` (text, cursor, focus) AND Neovim
//!   state (`mode`, `line`, `col`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::stream::LocalBoxStream;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, EntityInputHandler as _, Focusable as _,
    SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::{DesktopNvim, extract_runtime};
use crate::shared::backend::{Backend, Features, Reply};
use crate::shared::editor::{DocumentEditor, SAVE_DELAY};
use crate::shared::model::{BackendEvent, DocumentItem, ItemId, SearchItem, WorkspaceItem};
use crate::shared::nvim::{NvimMode, NvimRuntime, byte_offset_to_nvim_pos};

const WORKSPACE: ItemId = ItemId([10; 16]);
const DOC_A: ItemId = ItemId([11; 16]);

fn now<T: 'static>(value: T) -> Reply<T> {
    Box::pin(futures::future::ready(Ok(value)))
}

struct EditorTestBackend {
    texts: RefCell<BTreeMap<ItemId, String>>,
    titles: RefCell<BTreeMap<ItemId, String>>,
    save_count: RefCell<usize>,
}

impl EditorTestBackend {
    fn new(initial_text: &str) -> Rc<Self> {
        Rc::new(Self {
            texts: RefCell::new(BTreeMap::from([(DOC_A, initial_text.to_owned())])),
            titles: RefCell::new(BTreeMap::from([(DOC_A, "Test Note".to_owned())])),
            save_count: RefCell::new(0),
        })
    }

    fn set_external_text(&self, text: &str) {
        self.texts.borrow_mut().insert(DOC_A, text.to_owned());
    }
}

impl Backend for EditorTestBackend {
    fn label(&self) -> SharedString {
        "nvim-editor-test".into()
    }

    fn features(&self) -> Features {
        Features::default()
    }

    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
        now(vec![WorkspaceItem {
            workspace: WORKSPACE,
            name: Some("Notes".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        }])
    }

    fn documents(&self, _: ItemId) -> Reply<Vec<DocumentItem>> {
        let title = self
            .titles
            .borrow()
            .get(&DOC_A)
            .cloned()
            .unwrap_or_else(|| "Test Note".to_owned());
        now(vec![DocumentItem {
            resource: DOC_A,
            title,
            kind: refmd_model::KIND_MARKDOWN.into(),
            parent: None,
            trashed: None,
        }])
    }

    fn document_text(&self, _: ItemId, resource: ItemId) -> Reply<String> {
        now(self
            .texts
            .borrow()
            .get(&resource)
            .cloned()
            .unwrap_or_default())
    }

    fn search(&self, _: String) -> Reply<Vec<SearchItem>> {
        now(Vec::new())
    }

    fn create_workspace(&self, _: String) -> Reply<ItemId> {
        now(WORKSPACE)
    }

    fn create_document(&self, _: ItemId, _: String, _: String, _: Option<ItemId>) -> Reply<ItemId> {
        now(DOC_A)
    }

    fn set_text(&self, _: ItemId, resource: ItemId, text: String) -> Reply<()> {
        *self.save_count.borrow_mut() += 1;
        self.texts.borrow_mut().insert(resource, text);
        now(())
    }

    fn rename(&self, _: ItemId, resource: ItemId, title: String) -> Reply<()> {
        self.titles.borrow_mut().insert(resource, title);
        now(())
    }

    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        None
    }
}

/// Adapts real `DesktopNvim` (`nvim-opt.wasm`) for `gpui_kit::test`'s
/// single-threaded deterministic `TestScheduler`: delegates all Neovim I/O to
/// `DesktopNvim` while firing `subscribe_wake` on the GPUI test thread.
struct TestNvimRuntime {
    inner: Rc<DesktopNvim>,
    wakers: RefCell<Vec<UnboundedSender<()>>>,
}

impl TestNvimRuntime {
    fn new(inner: Rc<DesktopNvim>) -> Rc<Self> {
        Rc::new(Self {
            inner,
            wakers: RefCell::new(Vec::new()),
        })
    }

    fn wake(&self) {
        self.wakers
            .borrow_mut()
            .retain(|tx| tx.unbounded_send(()).is_ok());
    }
}

impl NvimRuntime for TestNvimRuntime {
    fn is_ready(&self) -> bool {
        self.inner.is_ready()
    }

    fn send_input(&self, keys: &str) {
        self.inner.send_input(keys);
    }

    fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        self.inner.sync_text(text, cursor);
    }

    fn switch_document(&self, doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        self.inner.switch_document(doc_key, text, cursor);
    }

    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        <DesktopNvim as NvimRuntime>::sync_text_and_input(self.inner.as_ref(), text, cursor, keys);
    }

    fn set_cursor(&self, line: usize, col: usize) {
        self.inner.set_cursor(line, col);
    }

    fn set_clipboard(&self, text: &str, keys: Option<&str>) {
        self.inner.set_clipboard(text, keys);
    }

    fn respond_display_motion(&self, msgid: u64, target: Option<(usize, usize)>) {
        self.inner.respond_display_motion(msgid, target);
    }

    fn set_viewport(&self, cols: u64, rows: u64, has_display_lines: bool) {
        self.inner.set_viewport(cols, rows, has_display_lines);
    }

    fn drain_events(&self) -> Vec<crate::shared::nvim::NvimEvent> {
        self.inner.drain_events()
    }

    fn subscribe_wake(&self) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded();
        let _ = tx.unbounded_send(());
        self.wakers.borrow_mut().push(tx);
        rx
    }
}

struct NvimEditorHarness {
    _runtime_dir: tempfile::TempDir,
    runtime: Rc<TestNvimRuntime>,
    backend: Rc<EditorTestBackend>,
    window: AnyWindowHandle,
    editor: Entity<DocumentEditor<EditorTestBackend>>,
}

impl NvimEditorHarness {
    fn start(cx: &mut TestAppContext, initial_text: &str) -> Option<Self> {
        Self::start_with_config(cx, initial_text, crate::shared::nvim::NvimConfig::default())
    }

    fn start_with_config(
        cx: &mut TestAppContext,
        initial_text: &str,
        config: crate::shared::nvim::NvimConfig,
    ) -> Option<Self> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let nvim_dir = manifest_dir.join("../../priv/static/nvim");
        let wasm = nvim_dir.join("nvim-opt.wasm");
        let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
        if !wasm.exists() || !runtime_tar.exists() {
            return None;
        }
        let runtime_dir = tempfile::tempdir().unwrap();
        extract_runtime(&runtime_tar, runtime_dir.path()).unwrap();
        let nvim =
            Rc::new(DesktopNvim::start_with_config(&wasm, runtime_dir.path(), config).unwrap());
        let runtime = TestNvimRuntime::new(nvim);

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });

        let backend = EditorTestBackend::new(initial_text);
        let backend_for_view = backend.clone();
        let nvim_for_view: Rc<dyn NvimRuntime> = runtime.clone();

        let (window, editor) = {
            crate::shared::open_test_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(1100.), px(760.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        let mut ed = DocumentEditor::new(
                            backend_for_view,
                            WORKSPACE,
                            DOC_A,
                            "Test Note",
                            window,
                            cx,
                        );
                        ed.set_nvim(Some(nvim_for_view), window, cx);
                        ed
                    })
                },
            )
            .expect("open test window")
        };

        let harness = Self {
            _runtime_dir: runtime_dir,
            runtime,
            backend,
            window,
            editor,
        };

        // Focus editor body so Neovim syncs on Ready.
        cx.update_window(harness.window, |_, window, cx| {
            harness.editor.update(cx, |ed, cx| {
                ed.body().update(cx, |body, cx| body.focus(window, cx));
            });
            window.render_frame(cx);
        })
        .unwrap();

        let ready = harness.wait_until(cx, Duration::from_secs(15), |ed, cx| {
            ed.nvim_status(cx)
                .is_some_and(|(ready, mode, _, _, _)| ready && mode == NvimMode::Normal)
        });
        assert!(ready, "Harness: nvim-wasm did not become ready");
        // Settle initial Normal-mode focus transition.
        harness.pump(cx, Duration::from_millis(80));
        Some(harness)
    }

    fn pump(&self, cx: &mut TestAppContext, duration: Duration) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            self.runtime.wake();
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.runtime.wake();
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    }

    fn wait_until<F>(&self, cx: &mut TestAppContext, timeout: Duration, pred: F) -> bool
    where
        F: Fn(&DocumentEditor<EditorTestBackend>, &gpui_kit::App) -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.runtime.wake();
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
            let ok = cx.read(|cx| pred(self.editor.read(cx), cx));
            if ok {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.runtime.wake();
        cx.run_until_parked();
        cx.read(|cx| pred(self.editor.read(cx), cx))
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn press_seq(&self, cx: &mut TestAppContext, keys: &[&str]) {
        for key in keys {
            self.press(cx, key);
            self.pump(cx, Duration::from_millis(25));
        }
    }

    /// Simulates typing into GPUI `EditorState` during Insert mode (`\n` -> `enter`).
    fn type_insert(&self, cx: &mut TestAppContext, text: &str) {
        for ch in text.chars() {
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                if ch == '\n' {
                    window.press("enter", cx);
                } else {
                    window.input(&ch.to_string(), cx);
                }
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    }

    /// Simulates the real RefMD auto-save + backend `DocumentChanged` -> `refresh()` cycle.
    fn trigger_autosave_and_refresh(&self, cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(SAVE_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| {
            self.editor.update(cx, |ed, cx| ed.refresh(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        self.pump(cx, Duration::from_millis(120));
    }

    fn wait_mode(&self, cx: &mut TestAppContext, expected: NvimMode) {
        let ok = self.wait_until(cx, Duration::from_secs(5), |ed, cx| {
            ed.nvim_status(cx)
                .is_some_and(|(ready, mode, _, _, _)| ready && mode == expected)
        });
        assert!(
            ok,
            "timed out waiting for mode {:?}; current status: {:?}, text: {:?}",
            expected,
            self.status(cx),
            self.body_text(cx)
        );
    }

    fn body_text(&self, cx: &TestAppContext) -> String {
        cx.read(|cx| self.editor.read(cx).body().read(cx).value().to_string())
    }

    fn state(&self, cx: &TestAppContext) -> crate::shared::nvim::NvimState {
        cx.read(|cx| self.editor.read(cx).nvim_state().clone())
    }

    fn body_cursor_pos(&self, cx: &TestAppContext) -> (usize, usize) {
        cx.read(|cx| {
            let body = self.editor.read(cx).body().read(cx);
            byte_offset_to_nvim_pos(body.value().as_ref(), body.cursor())
        })
    }

    fn status(&self, cx: &TestAppContext) -> Option<(bool, NvimMode, usize, usize, String)> {
        cx.read(|cx| {
            self.editor
                .read(cx)
                .nvim_status(cx)
                .map(|(r, m, l, c, s)| (r, m, l, c, s.to_owned()))
        })
    }

    fn is_body_input_focused(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            self.editor
                .read(cx)
                .body()
                .focus_handle(cx)
                .is_focused(window)
        })
        .unwrap()
    }

    fn is_editor_focused(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            self.editor.read(cx).is_body_focused(window, cx)
        })
        .unwrap()
    }

    /// Asserts GPUI editor text, Neovim mode/cursor, GPUI body cursor,
    /// and focus invariants together.
    fn assert_state(
        &self,
        cx: &mut TestAppContext,
        expected_text: &str,
        expected_mode: NvimMode,
        expected_cursor: Option<(usize, usize)>,
    ) {
        let ok = self.wait_until(cx, Duration::from_secs(4), |ed, cx| {
            let text_ok = ed.body().read(cx).value().as_ref() == expected_text;
            let status_ok = ed.nvim_status(cx).is_some_and(|(ready, mode, l, c, _)| {
                ready
                    && mode == expected_mode
                    && expected_cursor.is_none_or(|(el, ec)| (l, c) == (el, ec))
            });
            text_ok && status_ok
        });
        let actual_text = self.body_text(cx);
        let actual_status = self.status(cx);
        let actual_body_pos = self.body_cursor_pos(cx);
        assert!(
            ok,
            "editor state mismatch!\n  expected text:   {expected_text:?}\n  actual text:     {actual_text:?}\n  expected mode:   {expected_mode:?}\n  expected cursor: {expected_cursor:?}\n  actual status:   {actual_status:?}\n  actual body pos: {actual_body_pos:?}"
        );
        if let Some((el, ec)) = expected_cursor {
            assert_eq!(
                actual_body_pos,
                (el, ec),
                "GPUI body cursor diverged from Neovim cursor (text={actual_text:?})"
            );
        }
        let body_focused = self.is_body_input_focused(cx);
        let editor_focused = self.is_editor_focused(cx);
        assert!(editor_focused, "editor lost focus completely");
        match expected_mode {
            NvimMode::Insert => {
                assert!(
                    body_focused,
                    "Insert/Replace mode MUST focus GPUI body so the Insert cursor is visible (status={actual_status:?})"
                );
            }
            _ => {
                assert!(
                    !body_focused,
                    "Non-Insert mode {expected_mode:?} must focus Normal wrapper, not GPUI body"
                );
            }
        }
    }
}

#[gpui_kit::test]
fn editor_nvim_insert_multiline_and_autosave_no_duplication(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "hello") else {
        return;
    };
    h.assert_state(cx, "hello", NvimMode::Normal, Some((0, 0)));

    // 1. Enter Insert via `o` and type 3 lines, checking Insert focus & cursor at every line.
    h.press(cx, "o");
    h.wait_mode(cx, NvimMode::Insert);
    h.assert_state(cx, "hello\n", NvimMode::Insert, Some((1, 0)));

    h.type_insert(cx, "line one\n");
    h.assert_state(cx, "hello\nline one\n", NvimMode::Insert, Some((2, 0)));

    // Simulate auto-save + backend refresh firing mid-Insert (>300ms pause while typing)!
    h.trigger_autosave_and_refresh(cx);
    h.assert_state(cx, "hello\nline one\n", NvimMode::Insert, Some((2, 0)));

    h.type_insert(cx, "line two\nline three");
    h.assert_state(
        cx,
        "hello\nline one\nline two\nline three",
        NvimMode::Insert,
        Some((3, 10)),
    );

    // Trigger another auto-save mid-Insert before pressing Escape.
    h.trigger_autosave_and_refresh(cx);
    h.assert_state(
        cx,
        "hello\nline one\nline two\nline three",
        NvimMode::Insert,
        Some((3, 10)),
    );

    // Exit Insert: buffer MUST NOT duplicate any lines!
    h.press(cx, "escape");
    h.assert_state(
        cx,
        "hello\nline one\nline two\nline three",
        NvimMode::Normal,
        Some((3, 9)),
    );
    // Settle extra time to ensure no delayed Neovim echo duplicates the buffer.
    h.pump(cx, Duration::from_millis(200));
    h.assert_state(
        cx,
        "hello\nline one\nline two\nline three",
        NvimMode::Normal,
        Some((3, 9)),
    );
}

#[gpui_kit::test]
fn editor_nvim_insert_single_line_with_autosave_no_duplication(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "abc") else {
        return;
    };
    h.assert_state(cx, "abc", NvimMode::Normal, Some((0, 0)));

    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    h.assert_state(cx, "abc", NvimMode::Insert, Some((0, 3)));

    h.type_insert(cx, " def");
    // Auto-save + refresh fires mid-Insert on a single line!
    h.trigger_autosave_and_refresh(cx);
    h.assert_state(cx, "abc def", NvimMode::Insert, Some((0, 7)));

    h.type_insert(cx, " ghi");
    h.press(cx, "escape");
    h.assert_state(cx, "abc def ghi", NvimMode::Normal, Some((0, 10)));
    h.pump(cx, Duration::from_millis(200));
    h.assert_state(cx, "abc def ghi", NvimMode::Normal, Some((0, 10)));
}

#[gpui_kit::test]
fn editor_nvim_insert_line_breaks_and_backspace(cx: &mut TestAppContext) {
    // Inserting line breaks and deleting across line boundaries with Backspace.
    let Some(h) = NvimEditorHarness::start(cx, "blah\nblah2") else {
        return;
    };
    h.assert_state(cx, "blah\nblah2", NvimMode::Normal, Some((0, 0)));

    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "\n");
    h.press(cx, "escape");
    h.assert_state(cx, "\nblah\nblah2", NvimMode::Normal, Some((1, 0)));

    h.press_seq(cx, &["l", "l", "i"]);
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "\n");
    h.press(cx, "escape");
    h.assert_state(cx, "\nbl\nah\nblah2", NvimMode::Normal, Some((2, 0)));

    // Backspace across newline in Insert mode
    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);
    h.press(cx, "backspace");
    h.press(cx, "escape");
    h.assert_state(cx, "\nblah\nblah2", NvimMode::Normal, Some((1, 1)));
}

#[gpui_kit::test]
fn editor_nvim_insert_cursor_focus_on_all_entry_commands(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "first\nsecond") else {
        return;
    };
    h.assert_state(cx, "first\nsecond", NvimMode::Normal, Some((0, 0)));

    for &(cmd, expected_text, expected_pos) in &[
        ("i", "first\nsecond", (0, 0)),
        ("a", "first\nsecond", (0, 1)),
        ("A", "first\nsecond", (0, 5)),
        ("I", "first\nsecond", (0, 0)),
        ("o", "first\n\nsecond", (1, 0)),
    ] {
        h.press(cx, cmd);
        h.wait_mode(cx, NvimMode::Insert);
        h.assert_state(cx, expected_text, NvimMode::Insert, Some(expected_pos));
        h.press(cx, "escape");
        h.wait_mode(cx, NvimMode::Normal);
        if cmd == "o" {
            h.press(cx, "u");
            h.assert_state(cx, "first\nsecond", NvimMode::Normal, Some((0, 0)));
        } else {
            h.press(cx, "0");
            h.assert_state(cx, "first\nsecond", NvimMode::Normal, Some((0, 0)));
        }
    }
}

#[gpui_kit::test]
fn editor_nvim_insert_ctrl_keys_and_ime(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "alpha") else {
        return;
    };
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, " beta gamma");
    // <C-w> deletes last word ("gamma")
    h.press(cx, "ctrl-w");
    h.assert_state(cx, "alpha beta ", NvimMode::Insert, Some((0, 11)));

    // Japanese IME composition + commit + newline while in Insert mode
    cx.update_window(h.window, |_, window, cx| {
        let body = h.editor.read(cx).body().clone();
        body.update(cx, |body, cx| {
            body.replace_and_mark_text_in_range(None, "にほんご", None, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(h.editor.read(cx).body().read(cx).is_composing());
    });

    cx.update_window(h.window, |_, window, cx| {
        let body = h.editor.read(cx).body().clone();
        body.update(cx, |body, cx| {
            body.replace_text_in_range(None, "日本語", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    h.type_insert(cx, "\n二行目");
    h.press(cx, "escape");
    h.assert_state(
        cx,
        "alpha beta 日本語\n二行目",
        NvimMode::Normal,
        Some((1, 6)),
    );
}

#[gpui_kit::test]
fn editor_nvim_insert_arrow_movement_and_dot_repeat(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "blah1 blah2 blah3") else {
        return;
    };
    // Moving cursor with arrow keys in Insert mode stores cursor position on exit.
    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);
    h.press_seq(cx, &["right", "right", "right"]);
    h.press(cx, "escape");
    h.assert_state(cx, "blah1 blah2 blah3", NvimMode::Normal, Some((0, 2)));

    // Single-line Insert + dot-repeat `.`
    h.press(cx, "0");
    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "hi ");
    h.press(cx, "escape");
    h.assert_state(cx, "hi blah1 blah2 blah3", NvimMode::Normal, Some((0, 2)));
    h.press(cx, ".");
    h.assert_state(
        cx,
        "hihi  blah1 blah2 blah3",
        NvimMode::Normal,
        Some((0, 4)),
    );
}

#[gpui_kit::test]
fn editor_nvim_visual_mode_and_external_change_during_insert(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "one two three") else {
        return;
    };
    // Visual `viw` + `d` deletes "one"
    h.press_seq(cx, &["v", "i", "w"]);
    h.assert_state(cx, "one two three", NvimMode::Visual, Some((0, 2)));
    h.press(cx, "d");
    h.assert_state(cx, " two three", NvimMode::Normal, Some((0, 0)));

    // External change arriving mid-Insert must not duplicate text on Escape.
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, " four");
    // Flush pending auto-save before simulating an incoming remote CRDT merge.
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    h.backend.set_external_text(" two three four\nremote line");
    cx.update_window(h.window, |_, window, cx| {
        h.editor.update(cx, |ed, cx| ed.refresh(window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    h.pump(cx, Duration::from_millis(120));
    h.press(cx, "escape");
    h.assert_state(cx, " two three four\nremote line", NvimMode::Normal, None);
    h.pump(cx, Duration::from_millis(150));
    h.assert_state(cx, " two three four\nremote line", NvimMode::Normal, None);
}

#[gpui_kit::test]
fn editor_nvim_unfocused_split_pane_refresh_preserves_active_insert_cursor(
    cx: &mut TestAppContext,
) {
    let Some(h) = NvimEditorHarness::start(cx, "hello world") else {
        return;
    };
    // Create a second unfocused DocumentEditor sharing the exact same NvimRuntime
    // and Backend (as in `<C-w>v` split panes showing the same document).
    let pane2 = cx
        .update_window(h.window, |_, window, cx| {
            let backend = h.backend.clone();
            let runtime: Rc<dyn NvimRuntime> = h.runtime.clone();
            cx.new(|cx| {
                let mut ed =
                    DocumentEditor::new(backend, WORKSPACE, DOC_A, "Test Note", window, cx);
                ed.set_nvim(Some(runtime), window, cx);
                ed
            })
        })
        .unwrap();

    h.press(cx, "o");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "Alpha line one\nBeta line two\nGamma line three");

    // Auto-save + refresh BOTH the active pane and the unfocused split pane!
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    cx.update_window(h.window, |_, window, cx| {
        h.editor.update(cx, |ed, cx| ed.refresh(window, cx));
        pane2.update(cx, |ed, cx| ed.refresh(window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    h.pump(cx, Duration::from_millis(120));

    // Pressing Escape must keep cursor at end of line 3 (NOT jump to (0, 0) from pane2!)
    h.press(cx, "escape");
    h.assert_state(
        cx,
        "hello world\nAlpha line one\nBeta line two\nGamma line three",
        NvimMode::Normal,
        Some((3, 15)),
    );
}

#[gpui_kit::test]
fn editor_nvim_large_insert_escape_has_zero_flash_and_zero_crdt_churn(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "start:") else {
        return;
    };
    let chunk = "abcdefghij".repeat(30); // 300 chars
    let expected = format!("start:{chunk}");

    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    // Insert 300 chars into GPUI body
    cx.update_window(h.window, |_, window, cx| {
        window.input(&chunk, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(h.body_text(cx), expected);

    // Let auto-save commit the typed text to backend before pressing Escape.
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    let saves_before_esc = *h.backend.save_count.borrow();

    // Press Escape and sample EVERY poll tick: text must NEVER flash shorter or empty,
    // and Escape must NOT trigger any extra CRDT save_count writes!
    h.press(cx, "escape");
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut reached_normal = false;
    while Instant::now() < deadline {
        h.runtime.wake();
        cx.run_until_parked();
        cx.update_window(h.window, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let cur = h.body_text(cx);
        assert_eq!(
            cur, expected,
            "body flashed intermediate/partial text during <Esc> flush!"
        );
        if h.status(cx)
            .is_some_and(|(ready, mode, _, _, _)| ready && mode == NvimMode::Normal)
        {
            reached_normal = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(reached_normal, "did not reach Normal mode after <Esc>");
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(
        *h.backend.save_count.borrow(),
        saves_before_esc,
        "<Esc> flush must not cause spurious CRDT delete/re-insert saves"
    );
    h.assert_state(
        cx,
        &expected,
        NvimMode::Normal,
        Some((0, expected.len() - 1)),
    );

    // Counted insert (`5i-` + `<Esc>`) must still expand cleanly via the single final sync.
    h.press(cx, "0");
    h.press_seq(cx, &["5", "i"]);
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "-");
    h.press(cx, "escape");
    let expected_with_dashes = format!("-----{expected}");
    h.assert_state(cx, &expected_with_dashes, NvimMode::Normal, Some((0, 4)));
}

#[gpui_kit::test]
fn editor_nvim_continuous_typing_syncs_live_to_crdt_before_pause(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "") else {
        return;
    };
    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);

    // Leading edit from idle fires immediately at 0ms (no timer wait).
    let saves_before = *h.backend.save_count.borrow();
    cx.update_window(h.window, |_, window, cx| {
        window.input("a", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        *h.backend.save_count.borrow(),
        saves_before + 1,
        "first keystroke from idle must sync immediately at 0ms"
    );

    // Type continuously faster than SAVE_DELAY (9 more chars at 50ms intervals).
    // With leading + 80ms trailing throttle, CRDT saves keep firing live during typing!
    let mut mid_typing_saves = 0usize;
    for ch in "bcdefghij".chars() {
        cx.update_window(h.window, |_, window, cx| {
            window.input(&ch.to_string(), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        mid_typing_saves = *h.backend.save_count.borrow() - saves_before;
    }
    assert!(
        mid_typing_saves >= 4,
        "continuous typing must sync live to CRDT before pausing (got {mid_typing_saves} saves)"
    );
    // Final flush after pause
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(
        h.backend.texts.borrow().get(&DOC_A).map(String::as_str),
        Some("abcdefghij")
    );
}

#[gpui_kit::test]
fn editor_nvim_external_change_during_normal_and_insert(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "one\ntwo") else {
        return;
    };
    h.assert_state(cx, "one\ntwo", NvimMode::Normal, Some((0, 0)));

    // External change arrives while in Normal mode
    h.backend.set_external_text("one\ntwo\nthree");
    cx.update_window(h.window, |_, window, cx| {
        h.editor.update(cx, |ed, cx| ed.refresh(window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    h.pump(cx, Duration::from_millis(120));
    h.assert_state(cx, "one\ntwo\nthree", NvimMode::Normal, Some((0, 0)));
}

#[gpui_kit::test]
fn editor_nvim_display_line_motions_follow_gpui_soft_wrap(cx: &mut TestAppContext) {
    // A single logical line long enough to wrap onto multiple visual lines
    // inside the 900px editor column (far narrower than Neovim's old 120-col
    // hardcoded grid), followed by a second logical line.
    let long_line = (0..30)
        .map(|i| format!("word{i:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    let initial = format!("{long_line}\nsecond line");
    let Some(h) = NvimEditorHarness::start(cx, &initial) else {
        return;
    };
    h.assert_state(cx, &initial, NvimMode::Normal, Some((0, 0)));

    // Verify GPUI actually soft-wrapped logical line 0 onto >= 2 visual lines.
    let (y0, y_end_of_line0, line_h) = cx.read(|cx| {
        let body = h.editor.read(cx).body().read(cx);
        let b0 = body.range_to_bounds(&(0..0)).expect("row 0 start bounds");
        let end = long_line.len().saturating_sub(1);
        let be = body.range_to_bounds(&(end..end)).expect("row 0 end bounds");
        (b0.origin.y, be.origin.y, b0.size.height)
    });
    assert!(
        y_end_of_line0 > y0 + line_h * 0.5,
        "expected logical line 0 to soft-wrap across multiple visual lines (y0={y0:?}, y_end={y_end_of_line0:?})"
    );

    // Move right 4 chars, then press `gj`: must stay on logical line 0 and land
    // on visual line 2 (y == y0 + line_h), NOT jump to logical line 1 or col 120.
    h.press(cx, "4");
    h.press(cx, "l");
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, _| {
        ed.nvim_state().line == 0 && ed.nvim_state().col == 4
    }));

    h.press(cx, "g");
    h.press(cx, "j");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > 4
        }),
        "expected `gj` to advance within wrapped logical line 0, got {:?}",
        h.state(cx)
    );
    let col_after_gj = h.state(cx).col;
    let y_after_gj = cx.read(|cx| {
        let body = h.editor.read(cx).body().read(cx);
        body.range_to_bounds(&(col_after_gj..col_after_gj))
            .unwrap()
            .origin
            .y
    });
    assert!(
        (f32::from(y_after_gj) - f32::from(y0 + line_h)).abs() < f32::from(line_h) * 0.4,
        "expected `gj` to land on visual line 2 (y0={y0:?}, line_h={line_h:?}, y_after_gj={y_after_gj:?})"
    );

    // `g0` moves to the start of visual line 2 (strictly > 0, still on y_after_gj).
    h.press(cx, "g");
    h.press(cx, "0");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0
                && ed.nvim_state().col > 0
                && ed.nvim_state().col < col_after_gj
        }),
        "expected `g0` to land on start of visual line 2, got {:?}",
        h.state(cx)
    );
    let vis2_start = h.state(cx).col;
    let y_vis2_start = cx.read(|cx| {
        h.editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(vis2_start..vis2_start))
            .unwrap()
            .origin
            .y
    });
    assert!(
        (f32::from(y_vis2_start) - f32::from(y_after_gj)).abs() < 2.0,
        "expected `g0` to stay on visual line 2"
    );

    // `g$` moves to the last character of visual line 2 without spilling to visual line 3.
    h.press(cx, "g");
    h.press(cx, "$");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > vis2_start
        }),
        "expected `g$` to land on end of visual line 2, got {:?}",
        h.state(cx)
    );
    let vis2_end = h.state(cx).col;
    let y_vis2_end = cx.read(|cx| {
        h.editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(vis2_end..vis2_end))
            .unwrap()
            .origin
            .y
    });
    assert!(
        (f32::from(y_vis2_end) - f32::from(y_after_gj)).abs() < 2.0,
        "expected `g$` to stay on visual line 2 (y={y_vis2_end:?} vs {y_after_gj:?})"
    );

    // `gk` moves back up to visual line 1 (still pinned near the right edge after `g$`).
    h.press(cx, "g");
    h.press(cx, "k");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col < vis2_start
        }),
        "expected `gk` to move back to visual line 1, got {:?}",
        h.state(cx)
    );
    let vis1_col = h.state(cx).col;
    let y_vis1 = cx.read(|cx| {
        h.editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(vis1_col..vis1_col))
            .unwrap()
            .origin
            .y
    });
    assert!(
        (f32::from(y_vis1) - f32::from(y0)).abs() < 2.0,
        "expected `gk` to land on visual line 1 (y={y_vis1:?} vs y0={y0:?})"
    );

    // Operator-pending `dg$` from col 0 deletes ONLY visual line 1 inclusively,
    // leaving visual line 2+ and logical line 1 intact!
    h.press(cx, "g");
    h.press(cx, "0");
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, _| {
        ed.nvim_state().line == 0 && ed.nvim_state().col == 0
    }));
    h.press(cx, "d");
    h.press(cx, "g");
    h.press(cx, "$");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() != initial.as_str()
        }),
        "expected `dg$` to delete visual line 1"
    );
    let after_dg_dollar = h.body_text(cx);
    assert!(
        after_dg_dollar.starts_with(&long_line[vis2_start..]),
        "expected `dg$` to delete exactly visual line 1 (0..{vis2_start}), got {after_dg_dollar:?}"
    );
    assert!(
        after_dg_dollar.ends_with("\nsecond line"),
        "expected second logical line to stay intact"
    );
}

#[gpui_kit::test]
fn editor_nvim_display_line_motions_japanese_multibyte(cx: &mut TestAppContext) {
    let jp = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをん".repeat(3);
    let Some(h) = NvimEditorHarness::start(cx, &jp) else {
        return;
    };
    h.assert_state(cx, &jp, NvimMode::Normal, Some((0, 0)));

    let (y0, line_h) = cx.read(|cx| {
        let b = h
            .editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(0..0))
            .unwrap();
        (b.origin.y, b.size.height)
    });

    // `gj` on wrapped Japanese text lands on visual line 2 at a valid UTF-8 boundary.
    h.press(cx, "g");
    h.press(cx, "j");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > 0
        }),
        "expected `gj` to advance on wrapped Japanese line, got {:?}",
        h.state(cx)
    );
    let col2 = h.state(cx).col;
    assert!(jp.is_char_boundary(col2));
    let y2 = cx.read(|cx| {
        h.editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(col2..col2))
            .unwrap()
            .origin
            .y
    });
    assert!(
        y2 > y0 + line_h * 0.5,
        "expected `gj` on Japanese text to move down a visual line (y0={y0:?}, y2={y2:?})"
    );

    // `g$` stays on visual line 2 at a valid UTF-8 boundary.
    h.press(cx, "g");
    h.press(cx, "$");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > col2
        }),
        "expected `g$` to move to end of Japanese visual line 2"
    );
    let end2 = h.state(cx).col;
    assert!(jp.is_char_boundary(end2));
    let y_end2 = cx.read(|cx| {
        h.editor
            .read(cx)
            .body()
            .read(cx)
            .range_to_bounds(&(end2..end2))
            .unwrap()
            .origin
            .y
    });
    assert!((f32::from(y_end2) - f32::from(y2)).abs() < 2.0);
}

#[gpui_kit::test]
fn editor_nvim_replace_mode_overwrites_and_backspace_restores(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "hello world") else {
        return;
    };
    h.assert_state(cx, "hello world", NvimMode::Normal, Some((0, 0)));

    h.press(cx, "R");
    h.wait_mode(cx, NvimMode::Replace);
    for ch in ["H", "E", "L", "L", "O"] {
        h.press(cx, ch);
    }
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "HELLO world"
        }),
        "expected `R` to overwrite live, got {:?}",
        h.body_text(cx)
    );
    // Backspace in Replace mode restores overwritten original characters.
    h.press(cx, "backspace");
    h.press(cx, "backspace");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "HELlo world"
        }),
        "expected `<BS>` in Replace mode to restore original chars, got {:?}",
        h.body_text(cx)
    );
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.body_text(cx), "HELlo world");
}

#[gpui_kit::test]
fn editor_nvim_insert_ctrl_r_registers_expression_and_ctrl_o(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "alpha beta gamma") else {
        return;
    };
    // Yank "alpha" into named register `a` (`"ayiw`).
    h.press_seq(cx, &["\"", "a", "y", "i", "w"]);
    h.pump(cx, Duration::from_millis(120));

    // Enter Insert at end (`A`), type space, then `<C-r>a` to paste register `a`.
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, " ");
    h.press(cx, "ctrl-r");
    h.press(cx, "a");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "alpha beta gamma alpha"
        }),
        "expected `<C-r>a` in Insert mode to insert register `a`, got {:?}",
        h.body_text(cx)
    );

    // Expression register `<C-r>=2+3<CR>` in Insert mode.
    h.press(cx, "ctrl-r");
    h.press(cx, "=");
    h.wait_mode(cx, NvimMode::Command);
    h.press_seq(cx, &["2", "+", "3", "enter"]);
    h.wait_mode(cx, NvimMode::Insert);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "alpha beta gamma alpha5"
        }),
        "expected `<C-r>=2+3<CR>` to insert `5`, got {:?}",
        h.body_text(cx)
    );

    // `<C-o>0` jumps to column 0 while staying in Insert mode, then `<C-o>dw` deletes `alpha `.
    h.press(cx, "ctrl-o");
    h.press(cx, "0");
    h.pump(cx, Duration::from_millis(100));
    h.press(cx, "ctrl-o");
    h.press(cx, "d");
    h.press(cx, "w");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "beta gamma alpha5"
        }),
        "expected `<C-o>dw` to delete first word while staying in Insert, got {:?}",
        h.body_text(cx)
    );
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.body_text(cx), "beta gamma alpha5");
}

#[gpui_kit::test]
fn editor_nvim_hlsearch_incsearch_substitute_and_confirm(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "foo one foo\ntwo foo\nthree") else {
        return;
    };
    // `/foo<CR>` highlights all 3 occurrences in `NvimState.search_matches`.
    h.press(cx, "/");
    h.wait_mode(cx, NvimMode::Command);
    h.press_seq(cx, &["f", "o", "o"]);
    // Live incsearch populates search_matches BEFORE pressing Enter!
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().search_matches.len() == 3
        }),
        "expected live incsearch to populate 3 search matches, got {:?}",
        h.state(cx).search_matches
    );
    h.press(cx, "enter");
    h.wait_mode(cx, NvimMode::Normal);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().search_matches.len() == 3
        }),
        "expected hlsearch to keep 3 matches after Enter, got {:?}",
        h.state(cx).search_matches
    );

    // `:noh<CR>` clears search_matches.
    h.press(cx, ":");
    h.wait_mode(cx, NvimMode::Command);
    h.press_seq(cx, &["n", "o", "h", "enter"]);
    h.wait_mode(cx, NvimMode::Normal);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().search_matches.is_empty()
        }),
        "expected `:noh` to clear search_matches, got {:?}",
        h.state(cx).search_matches
    );

    // `:%s/foo/bar/gc<CR>` interactive confirmation: y, n, y.
    h.press(cx, ":");
    h.wait_mode(cx, NvimMode::Command);
    for ch in [
        "%", "s", "/", "f", "o", "o", "/", "b", "a", "r", "/", "g", "c", "enter",
    ] {
        h.press(cx, ch);
    }
    h.pump(cx, Duration::from_millis(120));
    h.press(cx, "y");
    h.pump(cx, Duration::from_millis(80));
    h.press(cx, "n");
    h.pump(cx, Duration::from_millis(80));
    h.press(cx, "y");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "bar one foo\ntwo bar\nthree"
        }),
        "expected `:%s/foo/bar/gc` with y/n/y to replace 1st and 3rd, got {:?}",
        h.body_text(cx)
    );
}

#[gpui_kit::test]
fn editor_nvim_text_objects_operators_macros_and_visual_block(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "say \"hello\" (keep)\n日本語A\n日本語B")
    else {
        return;
    };
    // `f"` -> `ci"` -> type `world` -> `<Esc>`.
    h.press_seq(cx, &["f", "\"", "c", "i", "\""]);
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "world");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.body_text(cx), "say \"world\" (keep)\n日本語A\n日本語B");

    // `f(` -> `da(` removes `(keep)`.
    h.press_seq(cx, &["f", "(", "d", "a", "("]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "say \"world\" \n日本語A\n日本語B"
        }),
        "expected `da(` to delete `(keep)`, got {:?}",
        h.body_text(cx)
    );

    // `0` -> `gUiw` uppercases `say` -> `SAY`.
    h.press_seq(cx, &["0", "g", "U", "i", "w"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "SAY \"world\" \n日本語A\n日本語B"
        }),
        "expected `gUiw` to uppercase word, got {:?}",
        h.body_text(cx)
    );

    // Visual Block `<C-v>` across Japanese lines 1 and 2 + `I> <Esc>` prefixes both lines!
    h.press_seq(cx, &["j", "0"]);
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, _| {
        ed.nvim_state().line == 1 && ed.nvim_state().col == 0
    }));
    h.press(cx, "ctrl-v");
    h.wait_mode(cx, NvimMode::VisualBlock);
    h.press(cx, "j");
    h.press(cx, "I");
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "> ");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "SAY \"world\" \n> 日本語A\n> 日本語B"
        }),
        "expected `<C-v>jI> <Esc>` to prefix both Japanese lines, got {:?}",
        h.body_text(cx)
    );

    // Macro `qaA!<Esc>q` on line 1, then `j@a` replays on line 2!
    h.press_seq(cx, &["q", "a", "A"]);
    h.wait_mode(cx, NvimMode::Insert);
    h.type_insert(cx, "!");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    h.press(cx, "q");
    h.press_seq(cx, &["j", "@", "a"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "SAY \"world\" \n> 日本語A!\n> 日本語B!"
        }),
        "expected macro replay `@a` to append `!` to line 2, got {:?}",
        h.body_text(cx)
    );
}

#[gpui_kit::test]
fn editor_nvim_ex_commands_emit_actions_without_killing_nvim(cx: &mut TestAppContext) {
    use crate::shared::editor::EditorEvent;
    use crate::shared::nvim::NvimWorkbenchAction;

    let Some(h) = NvimEditorHarness::start(cx, "stay alive") else {
        return;
    };
    let actions: Rc<RefCell<Vec<NvimWorkbenchAction>>> = Rc::new(RefCell::new(Vec::new()));
    let actions_sub = actions.clone();
    let _sub = cx.update_window(h.window, |_, _, cx| {
        cx.subscribe(&h.editor, move |_, event: &EditorEvent, _| {
            if let EditorEvent::NvimAction(act) = event {
                actions_sub.borrow_mut().push(act.clone());
            }
        })
    });

    for (cmd, expected) in [
        ("q", NvimWorkbenchAction::ClosePane),
        ("wq", NvimWorkbenchAction::SaveAndClose),
        ("vsp", NvimWorkbenchAction::Vsplit),
        ("sp", NvimWorkbenchAction::Hsplit),
        ("bn", NvimWorkbenchAction::NextTab),
        ("bp", NvimWorkbenchAction::PrevTab),
    ] {
        let before = actions.borrow().len();
        h.press(cx, ":");
        h.wait_mode(cx, NvimMode::Command);
        for ch in cmd.chars() {
            h.press(cx, &ch.to_string());
        }
        h.press(cx, "enter");
        assert!(
            h.wait_until(cx, Duration::from_secs(3), |_, _| {
                actions.borrow().len() > before
            }),
            "expected `:{cmd}` to emit {expected:?}"
        );
        assert_eq!(actions.borrow().last(), Some(&expected));
    }

    // Neovim must STILL be alive and editable after `:q` / `:wq`!
    h.press(cx, "x");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "tay alive"
        }),
        "expected Neovim to remain alive after `:q`/`:wq`, got {:?}",
        h.body_text(cx)
    );
}

#[gpui_kit::test]
fn editor_nvim_per_document_buffers_preserve_undo_and_marks(cx: &mut TestAppContext) {
    let Some(h) = NvimEditorHarness::start(cx, "docA line0\ndocA line1\ndocA line2") else {
        return;
    };
    // Edit Doc A (delete line 0 -> undo history entry 1) and set mark `a` on line 1 ("docA line2").
    h.press_seq(cx, &["d", "d"]);
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
        ed.body().read(cx).value().as_ref() == "docA line1\ndocA line2"
    }));
    h.press_seq(cx, &["j", "m", "a"]);
    h.pump(cx, Duration::from_millis(120));
    assert_eq!(h.state(cx).line, 1);

    // Blur DOC_A (as happens when switching tabs), switch the shared Neovim
    // runtime to a second document buffer ("doc-b"), edit it, and then re-focus
    // DOC_A so DocumentEditor calls `switch_document` back to DOC_A's buffer.
    cx.update_window(h.window, |_, window, cx| {
        window.blur(cx);
        window.render_frame(cx);
    })
    .unwrap();
    h.pump(cx, Duration::from_millis(60));
    h.runtime
        .switch_document("doc-b", "docB alpha\ndocB beta", Some((0, 0)));
    std::thread::sleep(Duration::from_millis(120));
    h.runtime.send_input("dd");
    std::thread::sleep(Duration::from_millis(150));
    let _ = h.runtime.drain_events();

    // Re-focus DOC_A — DocumentEditor automatically switches Neovim back to
    // DOC_A's preserved buffer!
    cx.update_window(h.window, |_, window, cx| {
        h.editor.update(cx, |ed, cx| {
            ed.body().update(cx, |body, cx| body.focus(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    h.pump(cx, Duration::from_millis(200));

    // Jump to line 0, then `'a` MUST jump back to mark `a` (line 1), AND `u` MUST
    // undo DOC_A's `dd` (restoring "docA line0")!
    h.press_seq(cx, &["g", "g"]);
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, _| {
        ed.nvim_state().line == 0
    }));
    h.press_seq(cx, &["'", "a"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 1
        }),
        "expected mark `'a` on Doc A to survive switching to Doc B and back, got {:?}",
        h.state(cx)
    );
    h.press(cx, "u");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "docA line0\ndocA line1\ndocA line2"
        }),
        "expected Doc A undo history to survive switching to Doc B and back, got {:?}",
        h.body_text(cx)
    );
}

#[gpui_kit::test]
fn editor_nvim_init_lua_operatorfunc_plug_gj_and_vim_notify(cx: &mut TestAppContext) {
    use crate::shared::nvim::NvimConfig;

    // Realistic core-user `init.lua`:
    // 1) Comment.nvim-style `operatorfunc` + `g@` (`gc`)
    // 2) `j` mapped to `<Plug>(refmd-gj)` when count == 0
    // 3) `vim.notify` message surfaced to RefMD
    let init_lua = r##"
_G.my_comment = function()
  local s = vim.fn.line("'[") - 1
  local e = vim.fn.line("']")
  local lines = vim.api.nvim_buf_get_lines(0, s, e, false)
  for i, l in ipairs(lines) do
    lines[i] = "# " .. l
  end
  vim.api.nvim_buf_set_lines(0, s, e, false, lines)
end
vim.keymap.set("n", "gc", function()
  vim.o.operatorfunc = "v:lua.my_comment"
  return "g@"
end, { expr = true })
vim.keymap.set({ "n", "x" }, "j", function()
  return vim.v.count == 0 and "<Plug>(refmd-gj)" or "j"
end, { expr = true, remap = true })
vim.notify("init.lua loaded!")
"##;
    let config = NvimConfig {
        init_lua: init_lua.to_owned(),
        plugins: Vec::new(),
    };
    let long_line = (0..26)
        .map(|i| format!("item{i:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    let initial = format!("{long_line}\nsecond\nthird");
    let Some(h) = NvimEditorHarness::start_with_config(cx, &initial, config) else {
        return;
    };
    cx.update_window(h.window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    h.pump(cx, Duration::from_millis(120));

    // 1) `vim.notify` surfaced in `nvim_state().message`.
    assert_eq!(
        h.state(cx).message.as_deref(),
        Some("init.lua loaded!"),
        "expected vim.notify from init.lua to surface in NvimState.message"
    );

    // 2) Bare `j` (count == 0) invokes `<Plug>(refmd-gj)` -> moves onto visual line 2 of line 0!
    h.press(cx, "j");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > 10
        }),
        "expected expr-mapped `j` -> `<Plug>(refmd-gj)` to move onto visual line 2, got {:?}",
        h.state(cx)
    );

    // 3) Counted `2j` jumps 2 logical lines down to line 2 ("third").
    h.press_seq(cx, &["2", "j"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 2
        }),
        "expected counted `2j` to jump 2 logical lines to line 2, got {:?}",
        h.state(cx)
    );

    // 4) `g@` / `operatorfunc` (`gck`) comments lines 1 and 2 (`# second`, `# third`)!
    h.press_seq(cx, &["g", "c", "k"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().ends_with("\n# second\n# third")
        }),
        "expected `operatorfunc` + `g@` (`gck`) to comment lines 1..=2, got {:?}",
        h.body_text(cx)
    );
}
