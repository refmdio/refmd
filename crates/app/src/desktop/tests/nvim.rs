//! Real `nvim-opt.wasm` integration tests covering Neovim editing, motions,
//! Visual modes, undo, macros, registers, command line, and multi-byte text.
//!
//! Every test asserts intermediate cursor coordinates `(line, byte_col)`,
//! Neovim mode transitions, Visual selection `(anchor, head)` coordinates,
//! command-line / message outputs, and buffer text after each step.

use std::path::PathBuf;
use std::time::Duration;

use super::*;
use crate::shared::nvim::protocol::escape_nvim_input;
use crate::shared::nvim::{
    NvimMode, NvimRuntime as _, NvimSelection, NvimState, NvimWorkbenchAction,
};

fn start_test_nvim() -> Option<(tempfile::TempDir, DesktopNvim)> {
    let nvim_dir = PathBuf::from(std::env::var_os("REFMD_NVIM_ASSETS_DIR")?);
    let wasm = nvim_dir.join("nvim-opt.wasm");
    let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
    if !wasm.exists() || !runtime_tar.exists() {
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    extract_runtime(&runtime_tar, tmp.path()).unwrap();
    let nvim = DesktopNvim::start(&wasm, tmp.path()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        match nvim.recv_event(Duration::from_secs(1)) {
            Some(NvimEvent::Ready) => return Some((tmp, nvim)),
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
    panic!("nvim-wasm did not become ready");
}

fn sync_and_assert_no_echo(nvim: &DesktopNvim, text: &str, cursor: Option<(usize, usize)>) {
    // Drain any trailing events from the previous sub-case before syncing the next fixture.
    let pre = std::time::Instant::now() + Duration::from_millis(80);
    while std::time::Instant::now() < pre {
        if nvim.recv_event(Duration::from_millis(20)).is_none() {
            break;
        }
    }
    nvim.sync_text(text, cursor);
    let settle = std::time::Instant::now() + Duration::from_millis(220);
    while std::time::Instant::now() < settle {
        match nvim.recv_event(Duration::from_millis(45)) {
            Some(NvimEvent::BufferTextChanged(got)) => {
                panic!(
                    "sync_text echoed back / duplicated buffer: {got:?} (expected no echo for {text:?})"
                );
            }
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
}

fn wait_for_text(nvim: &DesktopNvim, expected: &str) -> String {
    let mut latest = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        match nvim.recv_event(Duration::from_millis(80)) {
            Some(NvimEvent::BufferTextChanged(text)) => {
                latest = text;
                if latest == expected {
                    return latest;
                }
            }
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
    latest
}

fn wait_for_state<F: Fn(&NvimState) -> bool>(nvim: &DesktopNvim, pred: F) -> Option<NvimState> {
    let mut last = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        match nvim.recv_event(Duration::from_millis(60)) {
            Some(NvimEvent::StateChanged(st)) => {
                if pred(&st) {
                    return Some(st);
                }
                last = Some(st);
            }
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
    last
}

fn assert_cursor(nvim: &DesktopNvim, line: usize, col: usize) -> NvimState {
    let st = wait_for_state(nvim, |s| s.line == line && s.col == col).unwrap_or_default();
    assert_eq!(
        (st.line, st.col),
        (line, col),
        "expected cursor ({line}, {col}), got ({}, {}) in mode {:?}",
        st.line,
        st.col,
        st.mode
    );
    st
}

fn assert_mode_and_cursor(
    nvim: &DesktopNvim,
    mode: NvimMode,
    line: usize,
    col: usize,
) -> NvimState {
    let st = wait_for_state(nvim, |s| s.mode == mode && s.line == line && s.col == col)
        .unwrap_or_default();
    assert_eq!(
        (st.mode, st.line, st.col),
        (mode, line, col),
        "expected ({mode:?}, {line}, {col}), got ({:?}, {}, {}) msg={:?} cmdline={:?}",
        st.mode,
        st.line,
        st.col,
        st.message,
        st.cmdline
    );
    st
}

fn assert_selection(nvim: &DesktopNvim, mode: NvimMode, expected: NvimSelection) -> NvimState {
    let st = wait_for_state(nvim, |s| s.mode == mode && s.selection == Some(expected))
        .unwrap_or_default();
    assert_eq!(
        (st.mode, st.selection),
        (mode, Some(expected)),
        "expected mode {mode:?} selection {expected:?}, got {:?} {:?}",
        st.mode,
        st.selection
    );
    st
}

fn wait_for_action(nvim: &DesktopNvim, expected: NvimWorkbenchAction) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        match nvim.recv_event(Duration::from_millis(80)) {
            Some(NvimEvent::WorkbenchAction(act)) if act == expected => return true,
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
    false
}

fn with_test_nvim(f: impl FnOnce(DesktopNvim)) {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };
    f(nvim);
}

/// Normal mode motions, editing last line, and insert entry (`i`/`a`/`I`/`A`).
#[test]
fn integ_01a_normal_motions_and_insert_entries() {
    with_test_nvim(|nvim| {
        // "Normal mode"
        sync_and_assert_no_echo(
            &nvim,
            "1abc\n\n2abc blah\n3abc blah blah\n4abc",
            Some((0, 0)),
        );
        nvim.send_input("ll");
        assert_cursor(&nvim, 0, 2);
        nvim.send_input("jj");
        assert_cursor(&nvim, 2, 2);
        nvim.send_input("x");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n2ac blah\n3abc blah blah\n4abc"),
            "1abc\n\n2ac blah\n3abc blah blah\n4abc"
        );
        assert_cursor(&nvim, 2, 2);
        nvim.send_input("d");
        assert_mode_and_cursor(&nvim, NvimMode::OperatorPending, 2, 2);
        nvim.send_input("w");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n2ablah\n3abc blah blah\n4abc"),
            "1abc\n\n2ablah\n3abc blah blah\n4abc"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 2, 2);
        nvim.send_input("0d$");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n\n3abc blah blah\n4abc"),
            "1abc\n\n\n3abc blah blah\n4abc"
        );
        assert_cursor(&nvim, 2, 0);
        nvim.send_input("dk");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n3abc blah blah\n4abc"),
            "1abc\n3abc blah blah\n4abc"
        );
        assert_cursor(&nvim, 1, 0);
        nvim.send_input("O<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n3abc blah blah\n4abc"),
            "1abc\n\n3abc blah blah\n4abc"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 1, 0);
        nvim.send_input("j");
        assert_cursor(&nvim, 2, 0);
        nvim.send_input("o<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n3abc blah blah\n\n4abc"),
            "1abc\n\n3abc blah blah\n\n4abc"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 3, 0);
        nvim.send_input("kO<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "1abc\n\n\n3abc blah blah\n\n4abc"),
            "1abc\n\n\n3abc blah blah\n\n4abc"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 2, 0);

        // "Editing last line doesnt insert new line"
        sync_and_assert_no_echo(&nvim, "1abc\n2abc", Some((0, 0)));
        nvim.send_input("jllx");
        assert_eq!(wait_for_text(&nvim, "1abc\n2ac"), "1abc\n2ac");
        assert_cursor(&nvim, 1, 2);

        // "Keys changing mode to the insert mode"
        sync_and_assert_no_echo(&nvim, "1abc", Some((0, 0)));
        nvim.send_input("A");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 4);
        nvim.send_input("<Esc>I");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 0);
        nvim.send_input("<Esc>O<Esc>");
        assert_eq!(wait_for_text(&nvim, "\n1abc"), "\n1abc");
        assert_cursor(&nvim, 0, 0);
        nvim.send_input("o<Esc>");
        assert_eq!(wait_for_text(&nvim, "\n\n1abc"), "\n\n1abc");
        assert_cursor(&nvim, 1, 0);

        // "Shift-A/Shift-I"
        sync_and_assert_no_echo(
            &nvim,
            "message ChatEntryNoteData {\n    // Note\n    string note = 1;\n},",
            Some((0, 0)),
        );
        nvim.send_input("j7l");
        assert_cursor(&nvim, 1, 7);
        nvim.send_input("A");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 1, 11);
        nvim.send_input("<Esc>gg0j7lI");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 1, 4);
        nvim.send_input("<Esc>gg0j4lA");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 1, 11);
        nvim.send_input("<Esc>");
    });
}

/// Text objects (`ci(`, `ca(`, `ca{`, `ci{`) and cursor after `dd`.
#[test]
fn integ_01b_text_objects_and_line_deletion() {
    with_test_nvim(|nvim| {
        // "Ci-ca-etc..."
        sync_and_assert_no_echo(
            &nvim,
            "text (first) text\ntext (second) text\ntext 'third' text\ntext { text\ntext block text\ntext } text\ntext { text\ntext block2 text\ntext } text\nend",
            Some((0, 0)),
        );
        nvim.send_input("6lci(");
        assert_eq!(
            wait_for_text(
                &nvim,
                "text () text\ntext (second) text\ntext 'third' text\ntext { text\ntext block text\ntext } text\ntext { text\ntext block2 text\ntext } text\nend"
            ),
            "text () text\ntext (second) text\ntext 'third' text\ntext { text\ntext block text\ntext } text\ntext { text\ntext block2 text\ntext } text\nend"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 6);
        nvim.send_input("<Esc>j08lca(");
        assert_eq!(
            wait_for_text(
                &nvim,
                "text () text\ntext  text\ntext 'third' text\ntext { text\ntext block text\ntext } text\ntext { text\ntext block2 text\ntext } text\nend"
            ),
            "text () text\ntext  text\ntext 'third' text\ntext { text\ntext block text\ntext } text\ntext { text\ntext block2 text\ntext } text\nend"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 1, 5);
        nvim.send_input("<Esc>jjj6lca{");
        assert_eq!(
            wait_for_text(
                &nvim,
                "text () text\ntext  text\ntext 'third' text\ntext  text\ntext { text\ntext block2 text\ntext } text\nend"
            ),
            "text () text\ntext  text\ntext 'third' text\ntext  text\ntext { text\ntext block2 text\ntext } text\nend"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 3, 5);
        nvim.send_input("<Esc>j07lci{");
        assert_eq!(
            wait_for_text(
                &nvim,
                "text () text\ntext  text\ntext 'third' text\ntext  text\ntext {} text\nend"
            ),
            "text () text\ntext  text\ntext 'third' text\ntext  text\ntext {} text\nend"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 4, 6);
        nvim.send_input("<Esc>");

        // "Cursor is ok after deleting the line"
        sync_and_assert_no_echo(&nvim, "a\n{\n    b\n    c\n}", Some((0, 0)));
        nvim.send_input("jj$dd");
        assert_eq!(wait_for_text(&nvim, "a\n{\n    c\n}"), "a\n{\n    c\n}");
        assert_cursor(&nvim, 2, 4);
    });
}

/// Large files (211 & 801 lines), tab-indented navigation, and edits on >1580-char lines.
#[test]
fn integ_01c_large_files_tabs_and_long_lines() {
    with_test_nvim(|nvim| {
        // "Cursor pos in large files - 1" (211 lines) & "2" (801 lines)
        sync_and_assert_no_echo(&nvim, "test", Some((0, 0)));
        let expected_211 = vec!["test"; 211].join("\n");
        nvim.send_input("yy210p");
        assert_eq!(wait_for_text(&nvim, &expected_211), expected_211);
        nvim.send_input("G");
        assert_cursor(&nvim, 210, 0);
        nvim.send_input("gg");
        assert_cursor(&nvim, 0, 0);

        sync_and_assert_no_echo(&nvim, "test", Some((0, 0)));
        let expected_801 = vec!["test"; 801].join("\n");
        nvim.send_input("yy800p");
        assert_eq!(wait_for_text(&nvim, &expected_801), expected_801);
        nvim.send_input("G");
        assert_cursor(&nvim, 800, 0);
        nvim.send_input("k");
        assert_cursor(&nvim, 799, 0);
        nvim.send_input("j");
        assert_cursor(&nvim, 800, 0);
        nvim.send_input("gg");
        assert_cursor(&nvim, 0, 0);

        // "Navigating with tab indents"
        sync_and_assert_no_echo(&nvim, "\t\tte\tst", Some((0, 0)));
        nvim.send_input("gg0l");
        assert_cursor(&nvim, 0, 1);
        nvim.send_input("x");
        assert_eq!(wait_for_text(&nvim, "\tte\tst"), "\tte\tst");
        assert_cursor(&nvim, 0, 1);
        nvim.send_input("lx");
        assert_eq!(wait_for_text(&nvim, "\tt\tst"), "\tt\tst");
        assert_cursor(&nvim, 0, 2);
        nvim.send_input("llx");
        assert_eq!(wait_for_text(&nvim, "\tt\ts"), "\tt\ts");
        assert_cursor(&nvim, 0, 3);

        // "Insert mode changes seen by neovim" & "Correctly set document version"
        sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
        nvim.send_input("iaaaaa<Esc>");
        assert_eq!(wait_for_text(&nvim, "aaaaa"), "aaaaa");
        nvim.send_input("0A");
        assert_cursor(&nvim, 0, 5);
        nvim.send_input("<Esc>");
        sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
        nvim.send_input("Stest<Esc>");
        assert_eq!(wait_for_text(&nvim, "test"), "test");

        // "Edit on long lines works" (>1580 chars)
        let long_line = format!("{} tailword", "a".repeat(1579));
        sync_and_assert_no_echo(&nvim, &format!("head\n{long_line}\nend"), Some((0, 0)));
        nvim.send_input("ggj$b");
        assert_cursor(&nvim, 1, 1580);
        nvim.send_input("iabc<Esc>");
        let expected_long_1 = format!("head\n{} abctailword\nend", "a".repeat(1579));
        assert_eq!(wait_for_text(&nvim, &expected_long_1), expected_long_1);
        assert_cursor(&nvim, 1, 1582);
        nvim.send_input("Axyz<Esc>");
        let expected_long_2 = format!("head\n{} abctailwordxyz\nend", "a".repeat(1579));
        assert_eq!(wait_for_text(&nvim, &expected_long_2), expected_long_2);
        assert_cursor(&nvim, 1, 1593);
        nvim.send_input("Ipre-<Esc>");
        let expected_long_3 = format!("head\npre-{} abctailwordxyz\nend", "a".repeat(1579));
        assert_eq!(wait_for_text(&nvim, &expected_long_3), expected_long_3);
        assert_cursor(&nvim, 1, 3);
        nvim.send_input("$");
        assert_cursor(&nvim, 1, 1597);
    });
}

/// Insert mode line breaks, backspaces, multi-line replacements, and repeat.
#[test]
fn integ_02a_insert_mode_line_breaks_and_edits() {
    with_test_nvim(|nvim| {
        // "Line change"
        sync_and_assert_no_echo(&nvim, "blah\nblah2", Some((0, 0)));
        nvim.send_input("llitest<Down>test<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "bltestah\nblah2test"),
            "bltestah\nblah2test"
        );

        // "Inserting line breaks"
        sync_and_assert_no_echo(&nvim, "blah\nblah2", Some((0, 0)));
        nvim.send_input("i<CR><Esc>");
        assert_eq!(wait_for_text(&nvim, "\nblah\nblah2"), "\nblah\nblah2");
        assert_cursor(&nvim, 1, 0);
        nvim.send_input("lli<CR><Esc>");
        assert_eq!(wait_for_text(&nvim, "\nbl\nah\nblah2"), "\nbl\nah\nblah2");
        assert_cursor(&nvim, 2, 0);
        nvim.send_input("lla<CR><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "\nbl\nah\n\nblah2"),
            "\nbl\nah\n\nblah2"
        );
        assert_cursor(&nvim, 3, 0);

        // "Deleting lines - backspace"
        sync_and_assert_no_echo(&nvim, "blah1\n\n\nblah2\n\n\n\nblah3", Some((0, 0)));
        nvim.send_input("jjji<BS><BS><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1\nblah2\n\n\n\nblah3"),
            "blah1\nblah2\n\n\n\nblah3"
        );
        nvim.send_input("jjjji<BS><BS><BS><BS><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1\nblah2blah3"),
            "blah1\nblah2blah3"
        );

        // "Deleting lines - del"
        sync_and_assert_no_echo(&nvim, "blah1\n\n\nblah2", Some((0, 0)));
        nvim.send_input("A<Del><Del><Esc>");
        assert_eq!(wait_for_text(&nvim, "blah1\nblah2"), "blah1\nblah2");
        nvim.send_input("a<Del><Esc>");
        assert_eq!(wait_for_text(&nvim, "blah1blah2"), "blah1blah2");

        // "Changes after inserting and deleting newlines"
        sync_and_assert_no_echo(&nvim, "blah1\n\n\nblah2\n\nblah3", Some((0, 0)));
        nvim.send_input("jjjAtest<Up><Del><Down><Down><Down><End>test<Up><CR><CR><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1\n\nblah2test\n\n\n\nblah3test"),
            "blah1\n\nblah2test\n\n\n\nblah3test"
        );

        // "Deleting multiple lines" & "Replacing multiple lines" (same / + / - line count)
        sync_and_assert_no_echo(&nvim, "blah1\n\n\nblah2\n\nblah3", Some((0, 0)));
        nvim.send_input("jjjAtest<Esc>ggV2jd");
        assert_eq!(
            wait_for_text(&nvim, "blah2test\n\nblah3"),
            "blah2test\n\nblah3"
        );
        sync_and_assert_no_echo(&nvim, "a\nb\nblah1\nblah2", Some((0, 0)));
        nvim.send_input("Vj yjjVjp".replace(' ', "").as_str());
        assert_eq!(wait_for_text(&nvim, "a\nb\na\nb"), "a\nb\na\nb");
        sync_and_assert_no_echo(&nvim, "a\nb\nblah1\nblah2", Some((0, 0)));
        nvim.send_input("VjyjjVp");
        assert_eq!(
            wait_for_text(&nvim, "a\nb\na\nb\nblah2"),
            "a\nb\na\nb\nblah2"
        );
        sync_and_assert_no_echo(&nvim, "a\nb\nblah1\nblah2", Some((0, 0)));
        nvim.send_input("yyjjVjp");
        assert_eq!(wait_for_text(&nvim, "a\nb\na"), "a\nb\na");

        // "Modifying new line with changes before and after"
        sync_and_assert_no_echo(&nvim, "a\nb", Some((0, 0)));
        nvim.send_input("jA1<Up>1<CR>test<Esc>");
        assert_eq!(wait_for_text(&nvim, "a1\ntest\nb1"), "a1\ntest\nb1");

        // "Removing modified line"
        sync_and_assert_no_echo(&nvim, "a\nb", Some((0, 0)));
        nvim.send_input("A<CR>a1<BS><BS><BS><Esc>");
        assert_eq!(wait_for_text(&nvim, "a\nb"), "a\nb");

        // "Doesn't produce ghost changes when inserting large chunk of text" (50 newlines)
        sync_and_assert_no_echo(&nvim, "a\n\nb", Some((0, 0)));
        let fifty_cr = "<CR>".repeat(50);
        let expected_50 = format!("a\n{}\nb", "\n".repeat(50));
        nvim.send_input(&format!("jI{fifty_cr}<Esc>"));
        assert_eq!(wait_for_text(&nvim, &expected_50), expected_50);

        // "Complex change - 1" (autoindent preserves leading space on lines 4, 5, 5.1)
        sync_and_assert_no_echo(&nvim, "1\n2\n3\n4\n5\n6\n7\n8\n9", Some((0, 0)));
        nvim.send_input("jji<Del><Del><Del><Del><Del><Del><CR><Up> 3<CR>4<CR>5<CR>5.1<Down><CR>6.1<CR>6.2<Down><Del><Del><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "1\n2\n 3\n 4\n 5\n 5.1\n6\n6.1\n6.2\n7\n9"),
            "1\n2\n 3\n 4\n 5\n 5.1\n6\n6.1\n6.2\n7\n9"
        );

        // "Moving cursor in insert mode stores cursor position on exit"
        sync_and_assert_no_echo(&nvim, "blah1 blah2 blah3", Some((0, 0)));
        nvim.send_input("i<Right><Right><Right><Esc>");
        assert_cursor(&nvim, 0, 2);

        // "Updates cursor position after exiting insert mode"
        sync_and_assert_no_echo(&nvim, "blah1 blah2 blah3", Some((0, 0)));
        nvim.send_input("A<BS>4<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1 blah2 blah4"),
            "blah1 blah2 blah4"
        );
        assert_cursor(&nvim, 0, 16);

        // "Handles keys typed immediately after sending escape key"
        sync_and_assert_no_echo(&nvim, "blah1 blah2", Some((0, 0)));
        nvim.send_input("0eaaaa<Esc>$");
        assert_eq!(wait_for_text(&nvim, "blah1aaa blah2"), "blah1aaa blah2");
        assert_cursor(&nvim, 0, 13);

        // "Insert mode racing with document changes"
        sync_and_assert_no_echo(&nvim, "blah1 blah2 blah3", Some((0, 0)));
        nvim.send_input("ee");
        assert_cursor(&nvim, 0, 10);
        nvim.send_input("ciwtest");
        assert_eq!(wait_for_text(&nvim, "blah1 test blah3"), "blah1 test blah3");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 10);
        nvim.send_input("<Esc>");

        // "Handles repeating last inserted text" (simple, middle, with newline)
        sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
        nvim.send_input("i1<Esc>a2<Esc>a3<Esc>a<C-a><Esc>");
        assert_eq!(wait_for_text(&nvim, "1233"), "1233");

        sync_and_assert_no_echo(&nvim, "blah1 blah3", Some((0, 0)));
        nvim.send_input("ea blah2<Esc>A<C-a><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1 blah2 blah3 blah2"),
            "blah1 blah2 blah3 blah2"
        );

        sync_and_assert_no_echo(&nvim, "blah1 blah3", Some((0, 0)));
        nvim.send_input("wiblah2<CR><Esc>A<C-a><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah1 blah2\nblah3blah2\n"),
            "blah1 blah2\nblah3blah2\n"
        );
    });
}

/// Insert-mode Ctrl shortcuts (`<C-o>`, `<C-a>`, `<C-r>`, `<C-w>`, `<C-h>`, `<C-u>`).
#[test]
fn integ_02b_insert_mode_ctrl_shortcuts() {
    with_test_nvim(|nvim| {
        // Insert-mode Ctrl keys (<C-o>, <C-a>, <C-r>, <C-w>, <C-h>, <C-u>):
        // 1. <C-o> cursor movement
        sync_and_assert_no_echo(&nvim, "test", Some((0, 2)));
        nvim.send_input("i123<C-o>h");
        assert_eq!(wait_for_text(&nvim, "te123st"), "te123st");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 4);
        nvim.send_input("<Esc>");

        // 2. <C-o> editing
        sync_and_assert_no_echo(&nvim, "test", Some((0, 2)));
        nvim.send_input("i123<Left><Left><C-o>x");
        assert_eq!(wait_for_text(&nvim, "te13st"), "te13st");
        assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 3);
        nvim.send_input("<Esc>");

        // 3. <C-a>
        sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
        nvim.send_input("iblah blah<Esc>o<C-a><Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah blah\nblah blah"),
            "blah blah\nblah blah"
        );
        assert_cursor(&nvim, 1, 8);

        // 4. <C-r> <reg>
        sync_and_assert_no_echo(&nvim, "blah blah", Some((0, 0)));
        nvim.send_input("\"yyyo<C-r>y<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "blah blah\nblah blah\n"),
            "blah blah\nblah blah\n"
        );
        assert_cursor(&nvim, 2, 0);

        // 5. <C-r> <Esc>
        sync_and_assert_no_echo(&nvim, "blah blah", Some((0, 0)));
        nvim.send_input("I<C-r><Esc>l<Esc>");
        assert_eq!(wait_for_text(&nvim, "lblah blah"), "lblah blah");
        assert_cursor(&nvim, 0, 0);

        // 6. <C-w> / <C-h>
        sync_and_assert_no_echo(&nvim, "blah blah", Some((0, 0)));
        nvim.send_input("wi<C-w><Esc>");
        assert_eq!(wait_for_text(&nvim, "blah"), "blah");
        assert_cursor(&nvim, 0, 0);
        nvim.send_input("ea<C-h><Esc>");
        assert_eq!(wait_for_text(&nvim, "bla"), "bla");
        assert_cursor(&nvim, 0, 2);

        // 7. <C-u>
        sync_and_assert_no_echo(&nvim, "blah blah", Some((0, 0)));
        nvim.send_input("wiblah blah<C-u><Esc>");
        assert_eq!(wait_for_text(&nvim, "blah blah"), "blah blah");
        assert_cursor(&nvim, 0, 4);
    });
}

/// Suite 3: Dot-repeat (`.`) and composite escape sequences.
/// counted insert + `cgn`.
#[test]
fn integ_03_dot_repeat() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };

    // "Adding - simple"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("I123<Esc>.");
    assert_eq!(wait_for_text(&nvim, "123123abc"), "123123abc");

    // "Adding - with newline"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("A12<CR>3<Esc>.");
    assert_eq!(wait_for_text(&nvim, "abc12\n312\n3"), "abc12\n312\n3");

    // "Adding - after newline"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("A<CR>123<Esc>.");
    assert_eq!(wait_for_text(&nvim, "abc\n123\n123"), "abc\n123\n123");

    // "Adding and deleting"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("A123<BS><BS><Esc>.");
    assert_eq!(wait_for_text(&nvim, "abc11"), "abc11");

    // "Entering special keycodes"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    let literal = "<BS><Cmd><LT><BS><BS><Right><Return>hello<Enter>";
    let escaped = escape_nvim_input(literal);
    nvim.send_input(&format!("A{escaped}<Esc>."));
    let expected_lit = format!("abc{literal}{literal}");
    assert_eq!(wait_for_text(&nvim, &expected_lit), expected_lit);

    // "Deleting"
    sync_and_assert_no_echo(&nvim, "abcabc", Some((0, 0)));
    nvim.send_input("A<BS><BS><Esc>.");
    assert_eq!(wait_for_text(&nvim, "ab"), "ab");

    // "Deleting - full change"
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("A123<BS><BS><BS><Esc>.");
    assert_eq!(wait_for_text(&nvim, "abc"), "abc");
    assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 2);

    // "Deleting - with newline"
    sync_and_assert_no_echo(&nvim, "1abc\n2abc\n3abc", Some((0, 0)));
    nvim.send_input("jjli<BS><BS><BS><Esc>.");
    assert_eq!(wait_for_text(&nvim, "1abcbabc"), "1abcbabc");

    // "Paste" (single-line insert paste + BS + dot-repeat)
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input("\"ay$A<C-r>a<BS><Esc>.");
    assert_eq!(wait_for_text(&nvim, "abcabab"), "abcabab");

    // "Multiline paste" (multi-line insert paste + BS + dot-repeat)
    sync_and_assert_no_echo(&nvim, "1abc\n2abc", Some((0, 0)));
    nvim.send_input("v$j$\"ayGA<C-r>a<BS><Esc>.");
    assert_eq!(
        wait_for_text(&nvim, "1abc\n2abc1abc\n2ab1abc\n2ab"),
        "1abc\n2abc1abc\n2ab1abc\n2ab"
    );

    // "O and o"
    sync_and_assert_no_echo(&nvim, "test1\ntest2\ntest3", Some((0, 0)));
    nvim.send_input("jloblah<Esc>0ggll.");
    assert_eq!(
        wait_for_text(&nvim, "test1\nblah\ntest2\nblah\ntest3"),
        "test1\nblah\ntest2\nblah\ntest3"
    );
    nvim.send_input("0ggjOblah2<Esc>0ggll.");
    assert_eq!(
        wait_for_text(&nvim, "blah2\ntest1\nblah2\nblah\ntest2\nblah\ntest3"),
        "blah2\ntest1\nblah2\nblah\ntest2\nblah\ntest3"
    );

    // "inew word inside line"
    sync_and_assert_no_echo(&nvim, "test1\ntest2", Some((0, 0)));
    nvim.send_input("gg0llinew word<Esc>0jll.");
    assert_eq!(
        wait_for_text(&nvim, "tenew wordst1\ntenew wordst2"),
        "tenew wordst1\ntenew wordst2"
    );

    // "With o and undo"
    sync_and_assert_no_echo(&nvim, "test1\ntest2\ntest3", Some((0, 0)));
    nvim.send_input("o<CR><CR><CR><Esc>j.");
    assert_eq!(
        wait_for_text(&nvim, "test1\n\n\n\n\ntest2\n\n\n\n\ntest3"),
        "test1\n\n\n\n\ntest2\n\n\n\n\ntest3"
    );
    nvim.send_input("u");
    assert_eq!(
        wait_for_text(&nvim, "test1\n\n\n\n\ntest2\ntest3"),
        "test1\n\n\n\n\ntest2\ntest3"
    );
    nvim.send_input("u");
    assert_eq!(
        wait_for_text(&nvim, "test1\ntest2\ntest3"),
        "test1\ntest2\ntest3"
    );

    // "Deleting before adding #1580"
    sync_and_assert_no_echo(&nvim, "aaaaaa\nbbbbbb", Some((0, 0)));
    nvim.send_input("ggA<BS><BS><BS>123<Esc>j$.");
    assert_eq!(wait_for_text(&nvim, "aaa123\nbbb123"), "aaa123\nbbb123");

    // Counted insert + dot-repeat & cgn + dot-repeat
    sync_and_assert_no_echo(&nvim, "title\n\n", Some((1, 0)));
    nvim.send_input("5i-<Esc>j.");
    assert_eq!(
        wait_for_text(&nvim, "title\n-----\n-----"),
        "title\n-----\n-----"
    );
    sync_and_assert_no_echo(&nvim, "foo bar foo baz foo", Some((0, 0)));
    nvim.send_input("/foo<CR>cgnqux<Esc>.");
    assert_eq!(
        wait_for_text(&nvim, "foo bar qux baz qux"),
        "foo bar qux baz qux"
    );
}

/// Visual character and visual line selection modes.
#[test]
fn integ_04a_visual_char_and_line_modes() {
    with_test_nvim(|nvim| {
        // "Visual mode" (forward, backward, Esc clear)
        sync_and_assert_no_echo(&nvim, "blah abc\nblah2 abc\nblah3 abc", Some((0, 0)));
        nvim.send_input("w");
        assert_cursor(&nvim, 0, 5);
        nvim.send_input("vww");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 5,
                head_line: 1,
                head_col: 6,
            },
        );
        nvim.send_input("d");
        assert_eq!(
            wait_for_text(&nvim, "blah bc\nblah3 abc"),
            "blah bc\nblah3 abc"
        );
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 5);
        nvim.send_input("j$vbbb");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 8,
                head_line: 0,
                head_col: 5,
            },
        );
        nvim.send_input("d");
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 4);
        nvim.send_input("0vlll");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 3,
            },
        );
        nvim.send_input("<Esc>");
        let st = assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 3);
        assert!(st.selection.is_none());

        // "vi-va" & "gv"
        sync_and_assert_no_echo(&nvim, "first\n{\na\nb\nc\n}\nlast", Some((0, 0)));
        nvim.send_input("jjjvi{");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 2,
                anchor_col: 0,
                head_line: 4,
                head_col: 1,
            },
        );
        nvim.send_input("<Esc>va{");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 0,
                head_line: 5,
                head_col: 0,
            },
        );
        nvim.send_input("<Esc>gggv");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 0,
                head_line: 5,
                head_col: 0,
            },
        );
        nvim.send_input("<Esc>");

        // "viw on last symbol"
        sync_and_assert_no_echo(&nvim, "test", Some((0, 0)));
        nvim.send_input("lllviw");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 3,
            },
        );
        nvim.send_input("<Esc>");

        // "Visual line mode"
        sync_and_assert_no_echo(
            &nvim,
            "abc1 abc2 abc3\nabc1 abc2 abc3\nabc1 abc2 abc3",
            Some((0, 0)),
        );
        nvim.send_input("jw");
        assert_cursor(&nvim, 1, 5);
        nvim.send_input("V");
        assert_selection(
            &nvim,
            NvimMode::VisualLine,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 5,
                head_line: 1,
                head_col: 5,
            },
        );
        nvim.send_input("www");
        assert_selection(
            &nvim,
            NvimMode::VisualLine,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 5,
                head_line: 2,
                head_col: 5,
            },
        );
        nvim.send_input("kk");
        assert_selection(
            &nvim,
            NvimMode::VisualLine,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 5,
                head_line: 0,
                head_col: 5,
            },
        );
        nvim.send_input("<Esc>");
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 5);
    });
}

/// Visual block mode (`<C-v>`) across short/empty lines and operators.
#[test]
fn integ_04b_visual_block_and_operators() {
    with_test_nvim(|nvim| {
        // "Visual block mode"
        sync_and_assert_no_echo(&nvim, "blah1 abc\nblah2 abc\nblah3 abc", Some((0, 0)));
        nvim.send_input("jw");
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 1, 6);
        nvim.send_input("<C-v>");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 6,
                head_line: 1,
                head_col: 6,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 6,
                head_line: 1,
                head_col: 7,
            },
        );
        nvim.send_input("j");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 6,
                head_line: 2,
                head_col: 7,
            },
        );
        nvim.send_input("kk0<Esc>");
        assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 0);
        nvim.send_input("w<C-v>bjd");
        assert_eq!(
            wait_for_text(&nvim, "bc\nbc\nblah3 abc"),
            "bc\nbc\nblah3 abc"
        );

        // "Smaller or empty line between with visual block mode"
        sync_and_assert_no_echo(&nvim, "test\na\ntest\n\ntest2\n\ntest2", Some((0, 0)));
        nvim.send_input("ll<C-v>jjAblah<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "tesblaht\na  blah\ntesblaht\n\ntest2\n\ntest2"),
            "tesblaht\na  blah\ntesblaht\n\ntest2\n\ntest2"
        );
        nvim.send_input("0jjjjll<C-v>jjIblah<Esc>");
        assert_eq!(
            wait_for_text(
                &nvim,
                "tesblaht\na  blah\ntesblaht\n\nteblahst2\n\nteblahst2"
            ),
            "tesblaht\na  blah\ntesblaht\n\nteblahst2\n\nteblahst2"
        );

        // "Visual block mode - one column in multiple rows"
        sync_and_assert_no_echo(&nvim, "blah1 abc\nblah2 abc\nblah3 abc", Some((0, 0)));
        nvim.send_input("l<C-v>jjIt<Esc>");
        assert_eq!(
            wait_for_text(&nvim, "btlah1 abc\nbtlah2 abc\nbtlah3 abc"),
            "btlah1 abc\nbtlah2 abc\nbtlah3 abc"
        );

        // "Visual block mode - multi-width chars" (per-step selection coords)
        sync_and_assert_no_echo(&nvim, "hello\n你好\nhello", Some((0, 0)));
        nvim.send_input("<C-v>j");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 1,
                head_col: 0,
            },
        );
        nvim.send_input("j");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 0,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 1,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 2,
            },
        );
        nvim.send_input("<Esc>");

        // "Visual block mode - multi-width chars - virtcol within multibyte char"
        sync_and_assert_no_echo(&nvim, "hello\n-你好\nhello", Some((0, 0)));
        nvim.send_input("<C-v>jl");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 1,
                head_col: 1,
            },
        );
        nvim.send_input("j");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 1,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 2,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::VisualBlock,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 2,
                head_col: 3,
            },
        );
        nvim.send_input("<Esc>");

        // "Visual mode - $ is ok for upward selection"
        sync_and_assert_no_echo(&nvim, "blah1 abc\nblah2 abc\nblah3 abc", Some((0, 0)));
        nvim.send_input("jllvk$");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 1,
                anchor_col: 2,
                head_line: 0,
                head_col: 9,
            },
        );
        nvim.send_input("<Esc>");

        // "Cursor is ok for multiple cursor updates - issue #141" (> + gv + d)
        sync_and_assert_no_echo(&nvim, "test\ntest", Some((0, 0)));
        nvim.send_input("Vj>gvd");
        assert_eq!(wait_for_text(&nvim, ""), "");

        // Visual Line -> command line range (:'<,'>s/...)
        sync_and_assert_no_echo(&nvim, "a1\nb1\nc1", Some((0, 0)));
        nvim.send_input("Vj:s/1/2/<CR>");
        assert_eq!(wait_for_text(&nvim, "a2\nb2\nc1"), "a2\nb2\nc1");
    });
}

/// Suite 5: Undo/redo history and initial-load undo protection.
#[test]
fn integ_05_undo() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };

    // "U in new buffer doesnt undo initial content"
    sync_and_assert_no_echo(&nvim, "some line\notherline", Some((0, 0)));
    nvim.send_input("u");
    let settle = std::time::Instant::now() + Duration::from_millis(250);
    while std::time::Instant::now() < settle {
        if let Some(NvimEvent::BufferTextChanged(got)) = nvim.recv_event(Duration::from_millis(50))
        {
            panic!("initial `u` undid initial buffer content to: {got:?}");
        }
    }

    // "Undo points are correct after the insert mode"
    sync_and_assert_no_echo(&nvim, "some line\notherline", Some((0, 0)));
    nvim.send_input("jA<CR>blah<Esc>");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\nblah"),
        "some line\notherline\nblah"
    );
    nvim.send_input("A<CR>blah<Esc>");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\nblah\nblah"),
        "some line\notherline\nblah\nblah"
    );
    nvim.send_input("u");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\nblah"),
        "some line\notherline\nblah"
    );
    nvim.send_input("u");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline"),
        "some line\notherline"
    );

    // "Undo points are correct after newlines"
    sync_and_assert_no_echo(&nvim, "some line\notherline", Some((0, 0)));
    nvim.send_input("joblah<CR>blah<Esc>");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\nblah\nblah"),
        "some line\notherline\nblah\nblah"
    );
    nvim.send_input("u");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline"),
        "some line\notherline"
    );

    // "Undo points are correct after newlines - 2"
    sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
    nvim.send_input("iblah<CR>otherblah<Esc>");
    assert_eq!(wait_for_text(&nvim, "blah\notherblah"), "blah\notherblah");
    nvim.send_input("u");
    assert_eq!(wait_for_text(&nvim, ""), "");

    // "Buffer is ok after undo and o"
    sync_and_assert_no_echo(&nvim, "a\nb", Some((0, 0)));
    nvim.send_input("yypuo<Esc>");
    assert_eq!(wait_for_text(&nvim, "a\n\nb"), "a\n\nb");
    assert_cursor(&nvim, 1, 0);
    nvim.send_input("itest<Esc>");
    assert_eq!(wait_for_text(&nvim, "a\ntest\nb"), "a\ntest\nb");
    nvim.send_input("dd");
    assert_eq!(wait_for_text(&nvim, "a\nb"), "a\nb");

    // "Buffer ok after undo - 2"
    sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
    nvim.send_input("ia<CR>b<CR><CR>c<Esc>");
    assert_eq!(wait_for_text(&nvim, "a\nb\n\nc"), "a\nb\n\nc");
    nvim.send_input("u");
    assert_eq!(wait_for_text(&nvim, ""), "");
}

/// Multi-byte BMP, CJK, tabs, and combining diacritics.
#[test]
fn integ_06a_multibyte_bmp_cjk_tabs_and_combining() {
    with_test_nvim(|nvim| {
        // 1. "Works - 2col width chars"
        sync_and_assert_no_echo(&nvim, "测试微服务\n\n没办法跳转到最后一个", Some((0, 0)));
        nvim.send_input("ll");
        assert_cursor(&nvim, 0, 6);
        nvim.send_input("x");
        assert_eq!(
            wait_for_text(&nvim, "测试服务\n\n没办法跳转到最后一个"),
            "测试服务\n\n没办法跳转到最后一个"
        );
        assert_cursor(&nvim, 0, 6);
        nvim.set_cursor(2, 15);
        assert_cursor(&nvim, 2, 15);

        // 2. "Works - 1col-2byte width chars"
        sync_and_assert_no_echo(&nvim, "żżżżżżżż',\nńńńńńńńń',", Some((0, 0)));
        nvim.send_input("lll");
        assert_cursor(&nvim, 0, 6);
        nvim.send_input("x");
        assert_eq!(
            wait_for_text(&nvim, "żżżżżżż',\nńńńńńńńń',"),
            "żżżżżżż',\nńńńńńńńń',"
        );
        assert_cursor(&nvim, 0, 6);

        // 3. "Works - 1col-3byte width chars"
        sync_and_assert_no_echo(&nvim, "1ᵩᵩ123", Some((0, 0)));
        nvim.send_input("ll");
        assert_cursor(&nvim, 0, 4);
        nvim.send_input("ll");
        assert_cursor(&nvim, 0, 8);
        nvim.send_input("x");
        assert_eq!(wait_for_text(&nvim, "1ᵩᵩ13"), "1ᵩᵩ13");
        assert_cursor(&nvim, 0, 8);

        // 4-7. "Cursor is ok after exiting insert mode" (2col, 1col-2byte, 1col-3byte, EOL 1col-3byte)
        sync_and_assert_no_echo(&nvim, "测试微服务\n\n没办法跳转到最后一个", Some((0, 0)));
        nvim.send_input("lll");
        assert_cursor(&nvim, 0, 9);
        nvim.send_input("i<Esc>");
        assert_cursor(&nvim, 0, 6);

        sync_and_assert_no_echo(&nvim, "żżżżżżżż',\nńńńńńńńń',", Some((0, 0)));
        nvim.send_input("lll");
        assert_cursor(&nvim, 0, 6);
        nvim.send_input("i<Esc>");
        assert_cursor(&nvim, 0, 4);

        sync_and_assert_no_echo(&nvim, "1ᵩᵩ123", Some((0, 0)));
        nvim.send_input("lla<Esc>");
        assert_cursor(&nvim, 0, 4);
        nvim.send_input("lla<Esc>");
        assert_cursor(&nvim, 0, 8);

        sync_and_assert_no_echo(&nvim, "ᵩ123", Some((0, 0)));
        nvim.send_input("A<Esc>");
        assert_cursor(&nvim, 0, 5);

        // 8. "Multi byte with tabs"
        sync_and_assert_no_echo(&nvim, "\t\t测试\t微服务", Some((0, 0)));
        nvim.send_input("gg0l");
        assert_cursor(&nvim, 0, 1);
        nvim.send_input("l");
        assert_cursor(&nvim, 0, 2);
        nvim.send_input("x");
        assert_eq!(wait_for_text(&nvim, "\t\t试\t微服务"), "\t\t试\t微服务");
        assert_cursor(&nvim, 0, 2);
        nvim.send_input("ll");
        assert_cursor(&nvim, 0, 6);
        nvim.send_input("x");
        assert_eq!(wait_for_text(&nvim, "\t\t试\t服务"), "\t\t试\t服务");
        assert_cursor(&nvim, 0, 6);

        // 9. "Issue #503" (combining diacritics)
        let comb = "y\u{0302}ay\u{0302}by\u{0302}cy\u{0302}d = functiony\u{0302}(par1)";
        sync_and_assert_no_echo(&nvim, comb, Some((0, 0)));
        let paren_byte = comb.find('(').unwrap();
        nvim.send_input("f(l");
        assert_cursor(&nvim, 0, paren_byte + 1);
        nvim.send_input("ci(<Esc>");
        assert_eq!(
            wait_for_text(
                &nvim,
                "y\u{0302}ay\u{0302}by\u{0302}cy\u{0302}d = functiony\u{0302}()"
            ),
            "y\u{0302}ay\u{0302}by\u{0302}cy\u{0302}d = functiony\u{0302}()"
        );
    });
}

/// Multi-byte emoji and non-BMP visual mode selections.
#[test]
fn integ_06b_multibyte_emoji_and_non_bmp_visual_mode() {
    with_test_nvim(|nvim| {
        // 10. "Works - Emoji chars"
        sync_and_assert_no_echo(&nvim, "🚀🕵️💡🤣\n\n🕵️🕵️🕵️🕵️", Some((0, 0)));
        nvim.send_input("ll");
        // '🚀' (4B) + '🕵' (4B) + '\u{fe0f}' (3B) = 11B
        assert_cursor(&nvim, 0, 11);
        nvim.send_input("x");
        assert_eq!(
            wait_for_text(&nvim, "🚀🕵️🤣\n\n🕵️🕵️🕵️🕵️"),
            "🚀🕵️🤣\n\n🕵️🕵️🕵️🕵️"
        );
        assert_cursor(&nvim, 0, 11);
        nvim.send_input("jjdw");
        assert_eq!(wait_for_text(&nvim, "🚀🕵️🤣\n\n🕵️🕵️"), "🚀🕵️🤣\n\n🕵️🕵️");

        // 11. "Works - visual mode over chars outside the BMP" (a𝕜b)
        sync_and_assert_no_echo(&nvim, "a𝕜b", Some((0, 0)));
        nvim.send_input("v");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 0,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 1,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 5,
            },
        );
        nvim.send_input("<Esc>");

        // 12. "Works - visual mode over consecutive non-BMP chars" (a𝕜𝕝b)
        sync_and_assert_no_echo(&nvim, "a𝕜𝕝b", Some((0, 0)));
        nvim.send_input("vll");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 5,
            },
        );
        nvim.send_input("l");
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 9,
            },
        );
        nvim.send_input("<Esc>");

        // 13. "Works - visual mode across mixed BMP and non-BMP chars" (aᵩ𝕜b)
        sync_and_assert_no_echo(&nvim, "aᵩ𝕜b", Some((0, 0)));
        nvim.send_input("vll");
        // 'a' (1B) + 'ᵩ' (3B) = 4B -> start of '𝕜'
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 4,
            },
        );
        nvim.send_input("l");
        // + '𝕜' (4B) = 8B -> 'b'
        assert_selection(
            &nvim,
            NvimMode::Visual,
            NvimSelection {
                anchor_line: 0,
                anchor_col: 0,
                head_line: 0,
                head_col: 8,
            },
        );
        nvim.send_input("<Esc>");
    });
}

/// Suite 7: Ex command line, messages, and buffer write (`:w`/`ZZ`).
#[test]
fn integ_07_command_line_messages_write_and_incsearch() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };

    // "Navigates history" (<Up>, <Down>, prefix recall)
    sync_and_assert_no_echo(&nvim, "abc", Some((0, 0)));
    nvim.send_input(":lua vim.fn.histdel(':')<CR>");
    nvim.send_input(":call setline(1, 'hist1')<CR>");
    assert_eq!(wait_for_text(&nvim, "hist1"), "hist1");
    nvim.send_input(":call setline(1, 'hist2')<CR>");
    assert_eq!(wait_for_text(&nvim, "hist2"), "hist2");
    nvim.send_input(":call setline(1, <Up><Up><CR>");
    assert_eq!(wait_for_text(&nvim, "hist1"), "hist1");
    nvim.send_input(":call setline(1, <Up><Up><Down><CR>");
    assert_eq!(wait_for_text(&nvim, "hist1"), "hist1");

    // "Supports cmdline shortcuts" (<C-w>, <C-u>, <C-h>)
    nvim.send_input(":call setline(1, 'dropme<C-w>kept')<CR>");
    assert_eq!(wait_for_text(&nvim, "kept"), "kept");
    nvim.send_input(":junk<C-u>call setline(1, 'abx<C-h>')<CR>");
    assert_eq!(wait_for_text(&nvim, "ab"), "ab");

    // "Supports pasting from register" (<C-r>", <C-r>0, <C-r><C-w>)
    sync_and_assert_no_echo(&nvim, "abc def geh", Some((0, 0)));
    assert_cursor(&nvim, 0, 0);
    nvim.send_input("wyiwwdiw0:call setline(1, '<C-r>\"-<C-r>0-<C-r><C-w>')<CR>");
    assert_eq!(wait_for_text(&nvim, "geh-def-abc"), "geh-def-abc");

    // "Supports C-l" (search completion)
    sync_and_assert_no_echo(
        &nvim,
        "1abc\n\n2abc blah\n3abc blah blah\n4abc",
        Some((0, 0)),
    );
    nvim.send_input("/2<C-l><C-l><CR>");
    assert_cursor(&nvim, 2, 0);
    nvim.send_input("/a<C-l><C-l><CR>");
    assert_cursor(&nvim, 2, 1);

    // "Supports multiple levels of the command line" (<C-r>=)
    sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
    nvim.send_input(":normal i<C-r>='hello, ' . 'world!'<CR><CR>");
    assert_eq!(wait_for_text(&nvim, "hello, world!"), "hello, world!");

    // Rapid feedkeys & completing/aborting cmdline (#2079, L161/176/191/207)
    sync_and_assert_no_echo(&nvim, "some text", Some((0, 0)));
    nvim.send_input(":call feedkeys(\":echo 'hello, world'\\<LT>CR>\")<CR>");
    let st = wait_for_state(&nvim, |s| {
        s.message
            .as_deref()
            .is_some_and(|m| m.contains("hello, world"))
    });
    assert!(
        st.as_ref()
            .and_then(|s| s.message.as_deref())
            .is_some_and(|m| m.contains("hello, world")),
        "expected feedkeys echo message, got {st:?}"
    );
    // L176: incomplete command via feedkeys stays open and executes on <CR>
    nvim.send_input(":call feedkeys(\":call setline(1, 'from_feedkeys')\")<CR>");
    let _ = wait_for_state(&nvim, |s| s.mode == NvimMode::Command);
    nvim.send_input("<CR>");
    assert_eq!(wait_for_text(&nvim, "from_feedkeys"), "from_feedkeys");
    // L191 & L207: partial command setup, abort with <Esc>, re-setup and finish with )<CR>
    nvim.send_input(":call setline(1, 'aborted'<Esc>");
    nvim.send_input(":call setline(1, 'finished'");
    let _ = wait_for_state(&nvim, |s| s.mode == NvimMode::Command);
    nvim.send_input(")<CR>");
    assert_eq!(wait_for_text(&nvim, "finished"), "finished");

    // "Global replace confirmation" (:%s/hello/world/gc + y, y, n, y, y)
    sync_and_assert_no_echo(&nvim, "hello\nhello\nhello\nhello\nhello", Some((0, 0)));
    assert_cursor(&nvim, 0, 0);
    nvim.send_input(":%s/hello/world/gc<CR>");
    for key in ["y", "y", "n", "y", "y"] {
        std::thread::sleep(Duration::from_millis(40));
        nvim.send_input(key);
    }
    assert_eq!(
        wait_for_text(&nvim, "world\nworld\nhello\nworld\nworld"),
        "world\nworld\nhello\nworld\nworld"
    );

    // Ex global + sort + workbench actions (:w, ZZ, <C-w>v, gt)
    sync_and_assert_no_echo(&nvim, "cherry\ndrop me\napple\nbanana", Some((0, 0)));
    nvim.send_input(":%g/drop/d<CR>:sort<CR>");
    assert_eq!(
        wait_for_text(&nvim, "apple\nbanana\ncherry"),
        "apple\nbanana\ncherry"
    );
    nvim.send_input(":w<CR>");
    assert!(wait_for_action(&nvim, NvimWorkbenchAction::Save));
    nvim.send_input("ZZ");
    assert!(wait_for_action(&nvim, NvimWorkbenchAction::Save));
    nvim.send_input("<C-w>v");
    assert!(wait_for_action(&nvim, NvimWorkbenchAction::Vsplit));
    nvim.send_input("gt");
    assert!(wait_for_action(&nvim, NvimWorkbenchAction::NextTab));

    // Messages: echo/echom, messages history, messages clear, E492, E486
    nvim.send_input(":messages clear<CR>");
    nvim.send_input(":echom 'msg_one' | echom 'msg_two'<CR>");
    let m1 = wait_for_state(&nvim, |s| {
        s.message.as_deref().is_some_and(|m| m.contains("msg_two"))
    });
    assert!(
        m1.and_then(|s| s.message)
            .is_some_and(|m| m.contains("msg_two"))
    );
    nvim.send_input(":messages clear<CR>");
    nvim.send_input(":RefmdInvalidCmd<CR>");
    let m2 = wait_for_state(&nvim, |s| {
        s.message.as_deref().is_some_and(|m| m.contains("E492"))
    });
    assert!(
        m2.and_then(|s| s.message)
            .is_some_and(|m| m.contains("E492"))
    );
    nvim.send_input("/nonexistent_pattern_xyz<CR>");
    let m3 = wait_for_state(&nvim, |s| {
        s.message.as_deref().is_some_and(|m| m.contains("E486"))
    });
    assert!(
        m3.and_then(|s| s.message)
            .is_some_and(|m| m.contains("E486"))
    );
}

/// Suite 7b: Incremental search live cursor preview BEFORE <CR> (mode == Command) +
/// subsequent `/` search when register `/` is non-empty.
#[test]
fn integ_07b_incsearch() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };
    let mut big_lines: Vec<String> = (0..180).map(|i| format!("filler line {i}")).collect();
    big_lines[115] = "prefix target_bla suffix".to_owned();
    big_lines[170] = "prefix second_h2 suffix".to_owned();
    let big_doc = big_lines.join("\n");
    sync_and_assert_no_echo(&nvim, &big_doc, Some((0, 0)));
    nvim.send_input("gg/target_bla");
    let st_inc1 = wait_for_state(&nvim, |s| {
        s.mode == NvimMode::Command && s.cmdline.visible && s.cmdline.content == "target_bla"
    })
    .expect("incsearch cmdline active");
    assert_eq!(st_inc1.mode, NvimMode::Command);
    nvim.send_input("<CR>");
    assert_mode_and_cursor(&nvim, NvimMode::Normal, 115, 7);
    nvim.send_input("/second_h2");
    let st_inc2 = wait_for_state(&nvim, |s| {
        s.mode == NvimMode::Command && s.cmdline.visible && s.cmdline.content == "second_h2"
    })
    .expect("second incsearch cmdline active");
    assert_eq!(st_inc2.mode, NvimMode::Command);
    nvim.send_input("<CR>");
    assert_mode_and_cursor(&nvim, NvimMode::Normal, 170, 7);
}

/// Suite 8: Macros, yanking/pasting, external changes, marks (#543), and system clipboard.
#[test]
fn integ_08_macros_yanking_clipboard_external_and_jumping() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };

    // Macros: basic recording and playback
    sync_and_assert_no_echo(&nvim, "a1\nb2\nc3", Some((0, 0)));
    nvim.send_input("qa0xjq");
    assert_eq!(wait_for_text(&nvim, "1\nb2\nc3"), "1\nb2\nc3");
    nvim.send_input("2@a");
    assert_eq!(wait_for_text(&nvim, "1\n2\n3"), "1\n2\n3");

    // Macros with insert mode and cursor tracking while recording
    sync_and_assert_no_echo(&nvim, "a\nb\nc", Some((0, 0)));
    nvim.send_input("qaA123");
    assert_eq!(wait_for_text(&nvim, "a123\nb\nc"), "a123\nb\nc");
    assert_mode_and_cursor(&nvim, NvimMode::Insert, 0, 4);
    nvim.send_input("<Esc>jq2@a");
    assert_eq!(wait_for_text(&nvim, "a123\nb123\nc123"), "a123\nb123\nc123");

    // Insert mode remains usable after exiting macro insert mode
    sync_and_assert_no_echo(&nvim, "a\nb\nc", Some((0, 0)));
    nvim.send_input("qbA1<Esc>qot<BS><BS><Esc>");
    assert_eq!(wait_for_text(&nvim, "a1\nb\nc"), "a1\nb\nc");
    assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 1);

    // Macros with o/O
    sync_and_assert_no_echo(&nvim, "a\nb\nc", Some((0, 0)));
    nvim.send_input("qaotest<Esc>q");
    assert_eq!(wait_for_text(&nvim, "a\ntest\nb\nc"), "a\ntest\nb\nc");
    assert_cursor(&nvim, 1, 3);
    nvim.send_input("2@a");
    assert_eq!(
        wait_for_text(&nvim, "a\ntest\ntest\ntest\nb\nc"),
        "a\ntest\ntest\ntest\nb\nc"
    );
    assert_cursor(&nvim, 3, 3);
    nvim.send_input("qaOblah<Esc>q");
    assert_eq!(
        wait_for_text(&nvim, "a\ntest\ntest\nblah\ntest\nb\nc"),
        "a\ntest\ntest\nblah\ntest\nb\nc"
    );
    assert_cursor(&nvim, 3, 3);
    nvim.send_input("2@a");
    assert_eq!(
        wait_for_text(&nvim, "a\ntest\ntest\nblah\nblah\nblah\ntest\nb\nc"),
        "a\ntest\ntest\nblah\nblah\nblah\ntest\nb\nc"
    );
    assert_cursor(&nvim, 3, 3);

    // Yanking: yank and paste
    sync_and_assert_no_echo(&nvim, "some line\notherline", Some((1, 1)));
    nvim.send_input("yyp");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\notherline"),
        "some line\notherline\notherline"
    );
    assert_cursor(&nvim, 2, 0);
    nvim.set_cursor(1, 1);
    assert_cursor(&nvim, 1, 1);
    nvim.send_input("P");
    assert_eq!(
        wait_for_text(&nvim, "some line\notherline\notherline\notherline"),
        "some line\notherline\notherline\notherline"
    );
    assert_cursor(&nvim, 1, 0);

    // Yanking: pasting into single-line document
    sync_and_assert_no_echo(&nvim, "some line\notherline", Some((0, 0)));
    nvim.send_input("yj");
    sync_and_assert_no_echo(&nvim, "", Some((0, 0)));
    nvim.send_input("p");
    assert_eq!(
        wait_for_text(&nvim, "\nsome line\notherline"),
        "\nsome line\notherline"
    );
    assert_cursor(&nvim, 1, 0);
    sync_and_assert_no_echo(&nvim, "blah", Some((0, 0)));
    nvim.send_input("p");
    assert_eq!(
        wait_for_text(&nvim, "blah\nsome line\notherline"),
        "blah\nsome line\notherline"
    );
    assert_cursor(&nvim, 1, 0);

    // Yanking: pasting line after vi{
    sync_and_assert_no_echo(
        &nvim,
        "var test='a'\n\nfunction blah() {\n    var another;\n}\n",
        Some((0, 0)),
    );
    nvim.send_input("yy3jvi{p");
    assert_eq!(
        wait_for_text(
            &nvim,
            "var test='a'\n\nfunction blah() {\n\nvar test='a'\n}\n"
        ),
        "var test='a'\n\nfunction blah() {\n\nvar test='a'\n}\n"
    );

    // External changes and lowercase mark preservation across external edits
    sync_and_assert_no_echo(
        &nvim,
        "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7",
        Some((0, 0)),
    );
    sync_and_assert_no_echo(
        &nvim,
        "line1 changed - line 2 deleted\nline 3\nline 3.1\nline 3.2\nline 4\nline6\nline 6.1\nline 7\nline 8",
        Some((0, 0)),
    );
    nvim.send_input("maG");
    assert_cursor(&nvim, 8, 0);
    sync_and_assert_no_echo(
        &nvim,
        "LINE1 CHANGED\nline 3\nline 3.1\nline 3.2\nline 4\nline6\nline 6.1\nline 7\nline 8",
        None,
    );
    nvim.send_input("'a");
    assert_cursor(&nvim, 0, 0);

    // Join (J) + Increment (<C-a>)
    sync_and_assert_no_echo(&nvim, "item 1\nmiddle\nlast", Some((0, 0)));
    nvim.send_input("<C-a>J");
    assert_eq!(
        wait_for_text(&nvim, "item 2 middle\nlast"),
        "item 2 middle\nlast"
    );
}

/// System clipboard (`"+yy` / `"+p`) loads `$VIMRUNTIME/autoload/provider/clipboard.vim`
/// bundled in `nvim-wasm` `v0.1.2`. On Desktop, Wasmtime 51's p1 `fd_read`
/// wrapper cannot delegate non-stdin fds without losing guest memory export;
/// Web Worker VFS serves `clipboard.vim` directly and is verified in browser E2E.
#[test]
#[ignore = "Desktop Wasmtime p1 fd_read wrapper cannot delegate non-stdin fds; verified in Web Worker E2E"]
fn integ_09_system_clipboard_provider() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };
    sync_and_assert_no_echo(&nvim, "apple\nbanana\ncherry", Some((0, 0)));
    nvim.send_input("gg\"+yy");
    let mut yanked = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Some(NvimEvent::ClipboardWrite(text)) = nvim.recv_event(Duration::from_millis(100)) {
            yanked = Some(text);
            break;
        }
    }
    assert_eq!(yanked.as_deref(), Some("apple\n"));

    nvim.set_clipboard("from-host", Some("Go<Esc>\"+p"));
    assert_eq!(
        wait_for_text(&nvim, "apple\nbanana\ncherry\nfrom-host"),
        "apple\nbanana\ncherry\nfrom-host"
    );
}

#[test]
fn visual_all_yank_and_delete_transition_to_insert_promptly() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };
    let doc = (0..120)
        .map(|i| format!("Line {i:03}: The quick brown fox jumps over the lazy dog in markdown."))
        .collect::<Vec<_>>()
        .join("\n");
    sync_and_assert_no_echo(&nvim, &doc, Some((0, 0)));

    nvim.send_input("ggVG");
    assert_mode_and_cursor(&nvim, NvimMode::VisualLine, 119, 0);
    nvim.send_input("y");
    let _ = wait_for_state(&nvim, |s| s.mode == NvimMode::Normal).unwrap();
    let t1 = std::time::Instant::now();
    nvim.send_input("i");
    let st_i = wait_for_state(&nvim, |s| s.mode == NvimMode::Insert).unwrap();
    let dt_i = t1.elapsed();
    assert_eq!(st_i.mode, NvimMode::Insert);
    nvim.send_input("<Esc>");
    assert_mode_and_cursor(&nvim, NvimMode::Normal, 0, 0);

    nvim.send_input("ggVG");
    assert_mode_and_cursor(&nvim, NvimMode::VisualLine, 119, 0);
    nvim.send_input("d");
    let _ = wait_for_state(&nvim, |s| s.mode == NvimMode::Normal).unwrap();
    let t3 = std::time::Instant::now();
    nvim.send_input("i");
    let st_i2 = wait_for_state(&nvim, |s| s.mode == NvimMode::Insert).unwrap();
    let dt_i2 = t3.elapsed();
    assert_eq!(st_i2.mode, NvimMode::Insert);
    assert!(
        dt_i < Duration::from_millis(500),
        "yank->insert too slow: {dt_i:?}"
    );
    assert!(
        dt_i2 < Duration::from_millis(500),
        "delete->insert too slow: {dt_i2:?}"
    );
}

#[test]
fn yank_emits_clipboard_write_and_set_clipboard_pastes() {
    let Some((_tmp, nvim)) = start_test_nvim() else {
        return;
    };
    sync_and_assert_no_echo(&nvim, "apple\nbanana", Some((0, 0)));
    nvim.send_input("yy");
    let mut yanked = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Some(NvimEvent::ClipboardWrite(text)) = nvim.recv_event(Duration::from_millis(80)) {
            yanked = Some(text);
            break;
        }
    }
    assert_eq!(yanked.as_deref(), Some("apple\n"));

    nvim.set_clipboard("from-host\n", Some("Gp"));
    assert_eq!(
        wait_for_text(&nvim, "apple\nbanana\nfrom-host"),
        "apple\nbanana\nfrom-host"
    );
}

#[test]
fn init_lua_loads_pure_lua_plugin_via_require() {
    let Some(nvim_dir) = std::env::var_os("REFMD_NVIM_ASSETS_DIR").map(PathBuf::from) else {
        return;
    };
    let wasm = nvim_dir.join("nvim-opt.wasm");
    let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
    if !wasm.exists() || !runtime_tar.exists() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    extract_runtime(&runtime_tar, tmp.path()).unwrap();
    let config = crate::shared::nvim::NvimConfig {
        init_lua: r#"require("my_plug").setup("hello-from-plugin")"#.to_owned(),
        plugins: vec![crate::shared::nvim::NvimPlugin::single(
            "my_plug".to_owned(),
            r#"
local M = {}
function M.setup(msg)
  vim.keymap.set("n", "<leader>x", function()
    vim.api.nvim_buf_set_lines(0, 0, -1, false, { msg })
  end)
end
return M
"#
            .to_owned(),
        )],
    };
    let nvim = DesktopNvim::start_with_config(&wasm, tmp.path(), config).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        match nvim.recv_event(Duration::from_secs(1)) {
            Some(NvimEvent::Ready) => {
                ready = true;
                break;
            }
            Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
            _ => {}
        }
    }
    assert!(ready, "nvim-wasm did not become ready with user config");
    sync_and_assert_no_echo(&nvim, "initial", Some((0, 0)));
    nvim.send_input(" x");
    assert_eq!(
        wait_for_text(&nvim, "hello-from-plugin"),
        "hello-from-plugin"
    );
}
