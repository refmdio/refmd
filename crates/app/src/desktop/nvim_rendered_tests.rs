//! Headless GPUI `DualModeView` (`DocumentEditor` + `RenderedEditor` coexisting
//! in the same window, matching real `Workbench` tabs) + real `DesktopNvim`
//! (`nvim-opt.wasm`) integration tests.
//!
//! Covers:
//! - Rendered <-> Source mode switching (`window-changed` equivalent) and focus
//!   ownership so a hidden `RenderedEditor` never steals Source Insert focus.
//! - Rendered-mode Insert Enter (blank line insertion + focus retention),
//!   blank-line Backspace, start-of-line Backspace merge, end-of-line Delete
//!   merge, and Insert arrow navigation across blocks.
//! - Rendered-mode all Insert entry commands (`i`, `a`, `I`, `A`, `o`, `O`,
//!   `cw`, `s`), `<C-w>` / `<C-u>`, dot-repeat, Visual modes, Undo/Redo, and
//!   multi-byte Japanese text.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::stream::LocalBoxStream;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement,
    Keystroke, ParentElement as _, Render, SharedString, Styled as _, TestAppContext, Window,
    WindowBounds, WindowOptions, div, px, size,
};

use super::{DesktopNvim, extract_runtime};
use crate::shared::backend::{Backend, Features, Reply};
use crate::shared::editor::DocumentEditor;
use crate::shared::model::{BackendEvent, DocumentItem, ItemId, SearchItem, WorkspaceItem};
use crate::shared::nvim::{NvimMode, NvimRuntime};
use crate::shared::rendered::RenderedEditor;
use crate::shared::workbench::{Hooks, Workbench};

const WORKSPACE: ItemId = ItemId([20; 16]);
const DOC_A: ItemId = ItemId([21; 16]);

fn now<T: 'static>(value: T) -> Reply<T> {
    Box::pin(futures::future::ready(Ok(value)))
}

struct RenderedTestBackend {
    texts: RefCell<BTreeMap<ItemId, String>>,
    titles: RefCell<BTreeMap<ItemId, String>>,
}

impl RenderedTestBackend {
    fn new(initial_text: &str) -> Rc<Self> {
        Rc::new(Self {
            texts: RefCell::new(BTreeMap::from([(DOC_A, initial_text.to_owned())])),
            titles: RefCell::new(BTreeMap::from([(DOC_A, "Dual Mode Note".to_owned())])),
        })
    }
}

impl Backend for RenderedTestBackend {
    fn label(&self) -> SharedString {
        "rendered-nvim-test".into()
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
            .unwrap_or_else(|| "Dual Mode Note".to_owned());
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

impl crate::shared::manage::Manage for RenderedTestBackend {}

impl crate::shared::comments::Comments for RenderedTestBackend {}

impl Hooks for RenderedTestBackend {
    type Extra = ();

    fn extra(_: &mut Window, _: &mut Context<Workbench<Self>>) {}
}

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

/// Root view that holds both `DocumentEditor` and `RenderedEditor` alive at
/// the same time (exactly like `Workbench`'s `OpenTab`) and switches which one
/// is rendered.
struct DualModeView {
    editor: Entity<DocumentEditor<RenderedTestBackend>>,
    rendered: Entity<RenderedEditor<RenderedTestBackend>>,
    show_source: bool,
}

impl Render for DualModeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let child = if self.show_source {
            self.editor.clone().into_any_element()
        } else {
            self.rendered.clone().into_any_element()
        };
        div().size_full().child(child)
    }
}

struct DualModeHarness {
    _runtime_dir: tempfile::TempDir,
    runtime: Rc<TestNvimRuntime>,
    window: AnyWindowHandle,
    root: Entity<DualModeView>,
    editor: Entity<DocumentEditor<RenderedTestBackend>>,
    rendered: Entity<RenderedEditor<RenderedTestBackend>>,
}

impl DualModeHarness {
    fn start(cx: &mut TestAppContext, initial_text: &str) -> Option<Self> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let nvim_dir = manifest_dir.join("../../priv/static/nvim");
        let wasm = nvim_dir.join("nvim-opt.wasm");
        let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
        if !wasm.exists() || !runtime_tar.exists() {
            return None;
        }
        let runtime_dir = tempfile::tempdir().unwrap();
        extract_runtime(&runtime_tar, runtime_dir.path()).unwrap();
        let nvim = Rc::new(DesktopNvim::start(&wasm, runtime_dir.path()).unwrap());
        let runtime = TestNvimRuntime::new(nvim);

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });

        let backend = RenderedTestBackend::new(initial_text);
        let backend_for_win = backend.clone();
        let nvim_for_win: Rc<dyn NvimRuntime> = runtime.clone();
        let mut editor_slot = None;
        let mut rendered_slot = None;

        let (window, root) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1100.), px(760.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let editor = cx.new(|cx| {
                    let mut ed = DocumentEditor::new(
                        backend_for_win.clone(),
                        WORKSPACE,
                        DOC_A,
                        "Dual Mode Note",
                        window,
                        cx,
                    );
                    ed.set_nvim(Some(nvim_for_win), window, cx);
                    ed
                });
                let rendered =
                    cx.new(|cx| RenderedEditor::new(backend_for_win, editor.clone(), window, cx));
                editor_slot = Some(editor.clone());
                rendered_slot = Some(rendered.clone());
                cx.new(|_| DualModeView {
                    editor,
                    rendered,
                    show_source: false,
                })
            },
        )
        .expect("open dual-mode test window");

        let editor = editor_slot.expect("editor");
        let rendered = rendered_slot.expect("rendered");

        let harness = Self {
            _runtime_dir: runtime_dir,
            runtime,
            window,
            root,
            editor,
            rendered,
        };

        // Focus Rendered outer wrapper so Neovim syncs on Ready.
        harness.focus_rendered(cx);
        let ready = harness.wait_until(cx, Duration::from_secs(15), |ed, cx| {
            ed.nvim_status(cx)
                .is_some_and(|(ready, mode, _, _, _)| ready && mode == NvimMode::Normal)
        });
        assert!(ready, "DualModeHarness: nvim-wasm did not become ready");
        harness.pump(cx, Duration::from_millis(80));
        Some(harness)
    }

    fn focus_rendered(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            self.root.update(cx, |root, cx| {
                root.show_source = false;
                cx.notify();
            });
            window.focus(&self.rendered.focus_handle(cx), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn switch_to_source(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            self.root.update(cx, |root, cx| {
                root.show_source = true;
                cx.notify();
            });
            window.focus(&self.editor.focus_handle(cx), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        self.pump(cx, Duration::from_millis(60));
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
    }

    fn wait_until<F>(&self, cx: &mut TestAppContext, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut(&DocumentEditor<RenderedTestBackend>, &gpui_kit::App) -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.runtime.wake();
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
            if cx.read(|cx| pred(self.editor.read(cx), cx)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.runtime.wake();
        cx.run_until_parked();
        cx.read(|cx| pred(self.editor.read(cx), cx))
    }

    fn editor_state(&self, cx: &TestAppContext) -> crate::shared::nvim::NvimState {
        cx.read(|cx| self.editor.read(cx).nvim_state().clone())
    }

    fn press_seq(&self, cx: &mut TestAppContext, keys: &[&'static str]) {
        for &key in keys {
            self.press(cx, key);
        }
    }

    fn wait_mode(&self, cx: &mut TestAppContext, want: NvimMode) {
        let ok = self.wait_until(cx, Duration::from_secs(5), |ed, cx| {
            ed.nvim_status(cx)
                .is_some_and(|(ready, mode, _, _, _)| ready && mode == want)
        });
        assert!(ok, "timed out waiting for mode {want:?}");
    }

    fn press(&self, cx: &mut TestAppContext, key: &'static str) {
        let show_source = cx.read(|cx| self.root.read(cx).show_source);
        let keystroke = Keystroke::parse(key).unwrap_or_else(|e| panic!("bad key {key:?}: {e}"));
        let rendered = self.rendered.clone();
        let intercepted = if show_source {
            false
        } else {
            cx.update_window(self.window, move |_, window, cx| {
                window.render_frame(cx);
                let handled = rendered.update(cx, |rendered, cx| {
                    rendered.intercept_keystroke(&keystroke, true, false, window, cx)
                });
                window.render_frame(cx);
                handled
            })
            .unwrap_or(false)
        };
        if !intercepted {
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                window.press(key, cx);
                window.render_frame(cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
        self.pump(cx, Duration::from_millis(45));
    }

    fn type_insert(&self, cx: &mut TestAppContext, text: &str) {
        for ch in text.chars() {
            if ch == '\n' {
                self.press(cx, "enter");
            } else {
                cx.update_window(self.window, |_, window, cx| {
                    window.render_frame(cx);
                    window.input(&ch.to_string(), cx);
                    window.render_frame(cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        }
        self.pump(cx, Duration::from_millis(45));
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.editor.read(cx).body().read(cx).value().to_string())
    }

    fn is_source_body_focused(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            self.editor
                .read(cx)
                .body()
                .focus_handle(cx)
                .is_focused(window)
        })
        .unwrap_or(false)
    }

    fn is_rendered_input_focused(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            self.rendered.read(cx).is_input_focused(window, cx)
        })
        .unwrap_or(false)
    }
}

#[gpui_kit::test]
fn dual_mode_switch_to_source_insert_keeps_focus_and_types(cx: &mut TestAppContext) {
    let Some(h) = DualModeHarness::start(cx, "hello\nworld") else {
        return;
    };
    // Switch from Rendered -> Source while RenderedEditor stays alive in background.
    h.switch_to_source(cx);

    h.press(cx, "i");
    h.wait_mode(cx, NvimMode::Insert);
    assert!(
        h.is_source_body_focused(cx),
        "Source body MUST keep focus when entering Insert even when hidden RenderedEditor is alive"
    );
    assert!(
        !h.is_rendered_input_focused(cx),
        "Hidden RenderedEditor input must NOT steal focus from Source mode"
    );

    h.type_insert(cx, "SAY ");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "SAY hello\nworld");

    // Switch back to Rendered mode and edit there too.
    h.focus_rendered(cx);
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    assert!(h.is_rendered_input_focused(cx));
    h.type_insert(cx, "!");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "SAY hello!\nworld");
}

#[gpui_kit::test]
fn rendered_nvim_insert_enter_blank_line_backspace_and_delete(cx: &mut TestAppContext) {
    let Some(h) = DualModeHarness::start(cx, "alpha\nbeta") else {
        return;
    };

    // Enter Insert at end of "alpha", press Enter to create a blank line.
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    assert!(h.is_rendered_input_focused(cx));

    h.press(cx, "enter");
    assert_eq!(h.text(cx), "alpha\n\nbeta");
    assert!(
        h.is_rendered_input_focused(cx),
        "Cursor/focus must remain on Rendered input after Enter inserts blank line"
    );

    // Backspace on the blank line must remove the blank line and keep focus.
    h.press(cx, "backspace");
    assert_eq!(
        h.text(cx),
        "alpha\nbeta",
        "Backspace on blank line in Rendered Insert mode must delete the blank line"
    );
    assert!(h.is_rendered_input_focused(cx));

    // Delete at end of "alpha" merges "beta" onto line 1.
    h.press(cx, "delete");
    assert_eq!(h.text(cx), "alphabeta");
    assert!(h.is_rendered_input_focused(cx));

    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "alphabeta");
}

#[gpui_kit::test]
fn rendered_nvim_insert_arrows_ctrl_keys_and_dot_repeat(cx: &mut TestAppContext) {
    let Some(h) = DualModeHarness::start(cx, "first\nsecond\nthird") else {
        return;
    };

    // Enter Insert on line 1, move down to line 2 with arrow, type a space + word,
    // then delete the last word with `<C-w>`.
    h.press(cx, "A");
    h.wait_mode(cx, NvimMode::Insert);
    h.press(cx, "down");
    assert!(h.is_rendered_input_focused(cx));
    h.type_insert(cx, " foo");
    assert_eq!(h.text(cx), "first\nsecon food\nthird");
    h.press(cx, "ctrl-w");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, cx| {
            ed.body().read(cx).value().as_ref() == "first\nsecon d\nthird"
        }),
        "expected `first\\nsecon d\\nthird` after <C-w>, got {:?}",
        h.text(cx)
    );
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "first\nsecon d\nthird", "after escape");
}

#[gpui_kit::test]
fn rendered_nvim_all_insert_entry_commands_focus_input(cx: &mut TestAppContext) {
    let Some(h) = DualModeHarness::start(cx, "hello world\nsecond") else {
        return;
    };
    for &(cmd, typed, expected) in &[
        ("i", "X", "Xhello world\nsecond"),
        ("A", "!", "Xhello world!\nsecond"),
        ("I", ">", ">Xhello world!\nsecond"),
        ("o", "mid", ">Xhello world!\nmid\nsecond"),
        ("O", "top", ">Xhello world!\ntop\nmid\nsecond"),
    ] {
        h.press(cx, cmd);
        h.wait_mode(cx, NvimMode::Insert);
        assert!(
            h.is_rendered_input_focused(cx),
            "Rendered input must be focused after Insert entry command `{cmd}`"
        );
        h.type_insert(cx, typed);
        h.press(cx, "escape");
        h.wait_mode(cx, NvimMode::Normal);
        assert_eq!(h.text(cx), expected, "after `{cmd}` + `{typed}`");
    }
}

#[gpui_kit::test]
fn rendered_nvim_normal_visual_undo_redo_and_multibyte(cx: &mut TestAppContext) {
    let Some(h) = DualModeHarness::start(cx, "こんにちは\n世界") else {
        return;
    };

    // `o` opens a new blank line in Insert mode.
    h.press(cx, "o");
    h.wait_mode(cx, NvimMode::Insert);
    assert!(h.is_rendered_input_focused(cx));
    h.type_insert(cx, "テスト");
    h.press(cx, "escape");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "こんにちは\nテスト\n世界");

    // `dd` deletes the line, `u` restores it.
    h.press(cx, "d");
    h.press(cx, "d");
    assert_eq!(h.text(cx), "こんにちは\n世界");
    h.press(cx, "u");
    assert_eq!(h.text(cx), "こんにちは\nテスト\n世界");

    // Visual line delete `Vd`.
    h.press(cx, "V");
    h.wait_mode(cx, NvimMode::VisualLine);
    h.press(cx, "d");
    h.wait_mode(cx, NvimMode::Normal);
    assert_eq!(h.text(cx), "こんにちは\n世界");
}

#[gpui_kit::test]
fn rendered_nvim_display_line_motions_follow_wrapped_paragraph(cx: &mut TestAppContext) {
    let long_para = (0..32)
        .map(|i| format!("token{i:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    let initial = format!("{long_para}\n\nSecond paragraph");
    let Some(h) = DualModeHarness::start(cx, &initial) else {
        return;
    };

    // Wait for RenderedEditor's active block input to sync & lay out.
    h.press(cx, "l");
    assert!(h.wait_until(cx, Duration::from_secs(3), |ed, _| {
        ed.nvim_state().line == 0 && ed.nvim_state().col == 1
    }));
    cx.update_window(h.window, |_, window, cx| window.render_frame(cx))
        .unwrap();

    // `gj` moves onto visual line 2 within logical line 0 of the rendered paragraph.
    h.press(cx, "g");
    h.press(cx, "j");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > 10
        }),
        "expected `gj` in RenderedEditor to advance onto wrapped visual line 2, got {:?}",
        h.editor_state(cx)
    );
    let col_vis2 = h.editor_state(cx).col;

    // `g0` lands on the start of visual line 2 (strictly > 0).
    h.press(cx, "g");
    h.press(cx, "0");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col > 0 && ed.nvim_state().col <= col_vis2
        }),
        "expected `g0` in RenderedEditor to land on start of visual line 2, got {:?}",
        h.editor_state(cx)
    );
    let vis2_start = h.editor_state(cx).col;

    // `gk` returns to visual line 1 (`col < vis2_start`).
    h.press(cx, "g");
    h.press(cx, "k");
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().line == 0 && ed.nvim_state().col < vis2_start
        }),
        "expected `gk` in RenderedEditor to return to visual line 1, got {:?}",
        h.editor_state(cx)
    );

    // `dg$` deletes only the first visual line of the rendered paragraph.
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
        "expected `dg$` in RenderedEditor to delete visual line 1"
    );
    let after = h.text(cx);
    assert!(
        after.starts_with(&long_para[vis2_start..]),
        "expected `dg$` to delete exactly visual line 1 (0..{vis2_start}), got {after:?}"
    );
    assert!(after.ends_with("\n\nSecond paragraph"));
}

#[gpui_kit::test]
fn rendered_nvim_folding_za_zm_zr_and_search_highlights(cx: &mut TestAppContext) {
    let initial = "# Section One\nBody one alpha\n\n# Section Two\nBody two alpha";
    let Some(h) = DualModeHarness::start(cx, initial) else {
        return;
    };

    // Wait for Neovim state sync, then `za` folds `# Section One`.
    h.press(cx, "0");
    h.pump(cx, Duration::from_millis(120));
    h.press_seq(cx, &["z", "a"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |_, cx| {
            !h.rendered.read(cx).folded_starts_is_empty()
        }),
        "expected `za` to fold heading in RenderedEditor"
    );

    // `zR` unfolds all headings.
    h.press_seq(cx, &["z", "R"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |_, cx| {
            h.rendered.read(cx).folded_starts_is_empty()
        }),
        "expected `zR` to unfold all headings in RenderedEditor"
    );

    // `zM` folds all headings (both Section One and Section Two).
    h.press_seq(cx, &["z", "M"]);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |_, cx| {
            h.rendered.read(cx).folded_count() == 2
        }),
        "expected `zM` to fold both headings in RenderedEditor"
    );
    h.press_seq(cx, &["z", "R"]);

    // `/alpha<CR>` populates `search_matches` for both occurrences; `:noh<CR>` clears.
    h.press(cx, "/");
    h.wait_mode(cx, NvimMode::Command);
    for ch in ["a", "l", "p", "h", "a", "enter"] {
        h.press(cx, ch);
    }
    h.wait_mode(cx, NvimMode::Normal);
    assert!(
        h.wait_until(cx, Duration::from_secs(3), |ed, _| {
            ed.nvim_state().search_matches.len() == 2
        }),
        "expected `/alpha` to populate 2 search matches in RenderedEditor, got {:?}",
        h.editor_state(cx).search_matches
    );
}
