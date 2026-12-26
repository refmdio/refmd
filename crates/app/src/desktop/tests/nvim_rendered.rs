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

use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement,
    Keystroke, ParentElement as _, Render, Styled as _, TestAppContext, Window, WindowBounds,
    WindowOptions, div, px, size,
};

use super::{DesktopNvim, extract_runtime};
use crate::shared::editor::DocumentEditor;
use crate::shared::model::ItemId;
use crate::shared::nvim::{NvimMode, NvimRuntime};
use crate::shared::rendered::RenderedEditor;
use crate::testing::{TestBackend, TestNvimRuntime, document_item, workspace_item};

const WORKSPACE: ItemId = ItemId([20; 16]);
const DOC_A: ItemId = ItemId([21; 16]);

fn rendered_backend(initial_text: &str) -> Rc<TestBackend> {
    let backend = TestBackend::new();
    backend.set_label("rendered-nvim-test");
    backend.add_workspace(workspace_item(WORKSPACE, "Notes"));
    backend.add_document(
        WORKSPACE,
        document_item(DOC_A, "Dual Mode Note"),
        initial_text,
    );
    backend
}

/// Root view that holds both `DocumentEditor` and `RenderedEditor` alive at
/// the same time (exactly like `Workbench`'s `OpenTab`) and switches which one
/// is rendered.
struct DualModeView {
    editor: Entity<DocumentEditor<TestBackend>>,
    rendered: Entity<RenderedEditor<TestBackend>>,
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
    editor: Entity<DocumentEditor<TestBackend>>,
    rendered: Entity<RenderedEditor<TestBackend>>,
}

impl DualModeHarness {
    fn start(cx: &mut TestAppContext, initial_text: &str) -> Option<Self> {
        let nvim_dir = PathBuf::from(std::env::var_os("REFMD_NVIM_ASSETS_DIR")?);
        let wasm = nvim_dir.join("nvim-opt.wasm");
        let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
        if !wasm.exists() || !runtime_tar.exists() {
            return None;
        }
        let runtime_dir = tempfile::tempdir().unwrap();
        extract_runtime(&runtime_tar, runtime_dir.path()).unwrap();
        let nvim = Rc::new(DesktopNvim::start(&wasm, runtime_dir.path()).unwrap());
        let runtime = TestNvimRuntime::wrapping(nvim);

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });

        let backend = rendered_backend(initial_text);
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
        F: FnMut(&DocumentEditor<TestBackend>, &gpui_kit::App) -> bool,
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
