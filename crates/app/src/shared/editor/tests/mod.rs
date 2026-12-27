//! Headless tests of tabs and panes, the command palette, keyboard
//! shortcuts, rendered editing, and presence.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Entity, EntityInputHandler as _,
    TestAppContext, WindowBounds, WindowOptions, px, size,
};

use crate::shared::commands::{Command, parse};
use crate::shared::layout::{Axis, Mode};
use crate::shared::workbench::Workbench;
use crate::shared::{BackendEvent, ItemId, PresenceUpdate};
use crate::testing::{
    BackendSenders as Senders, TestBackend as Memory, document_item, workspace_item,
};

const WORKSPACE: ItemId = ItemId([1; 16]);
const ALPHA: ItemId = ItemId([2; 16]);
const BETA: ItemId = ItemId([3; 16]);

fn memory_backend() -> (Rc<Memory>, Senders) {
    let (backend, senders) = Memory::with_streams();
    backend.set_label("memory.example");
    backend.add_workspace(workspace_item(WORKSPACE, "Notes"));
    backend.add_document(
        WORKSPACE,
        document_item(ALPHA, "Alpha"),
        "# Alpha\n\nFirst paragraph\n\n- one\n- two",
    );
    backend.add_document(WORKSPACE, document_item(BETA, "Beta"), "Beta text");
    (backend, senders)
}

type Window = AnyWindowHandle;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
}

fn open(cx: &mut TestAppContext, backend: &Rc<Memory>) -> (Window, Entity<Workbench<Memory>>) {
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(800.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| cx.new(|cx| Workbench::new(backend, window, cx)),
        )
        .expect("open test window")
    };
    cx.run_until_parked();
    (handle, workbench)
}

fn act(
    cx: &mut TestAppContext,
    handle: Window,
    workbench: &Entity<Workbench<Memory>>,
    f: impl FnOnce(
        &mut Workbench<Memory>,
        &mut gpui_kit::Window,
        &mut gpui_kit::Context<Workbench<Memory>>,
    ),
) {
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| f(workbench, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn press(cx: &mut TestAppContext, handle: Window, keys: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for key in keys.split(' ') {
            window.press(key, cx);
        }
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn panes(cx: &TestAppContext, workbench: &Entity<Workbench<Memory>>) -> Vec<Vec<String>> {
    cx.read(|cx| {
        workbench
            .read(cx)
            .layout()
            .panes()
            .iter()
            .map(|pane| {
                pane.tabs
                    .iter()
                    .map(|tab| {
                        tab.page
                            .as_ref()
                            .map(|page| page.title.clone())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect()
    })
}

/// Drags with the pointer, from one point to another, in steps.
fn drag(
    window: &mut gpui_kit::Window,
    from: gpui_kit::Point<gpui_kit::Pixels>,
    to: gpui_kit::Point<gpui_kit::Pixels>,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestEventExt as _;
    let left = gpui_kit::MouseButton::Left;
    window.pointer_down(from, left, cx);
    window.pointer_move(
        from + gpui_kit::point(gpui_kit::px(8.), gpui_kit::px(2.)),
        Some(left),
        cx,
    );
    window.pointer_move(to, Some(left), cx);
    window.pointer_move(to, Some(left), cx);
    window.pointer_up(to, left, cx);
}

mod links_presence_and_lists;
mod rendered_blocks_and_search;
mod rendered_editing;
mod tabs_and_panes;

#[gpui_kit::test]
fn out_of_order_rename_does_not_revert_synced_title(cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use futures::channel::oneshot;

    type PendingRename = (String, oneshot::Sender<Result<(), String>>);

    init(cx);
    let (backend, _senders) = memory_backend();
    let renames: Rc<RefCell<VecDeque<PendingRename>>> = Rc::new(RefCell::new(VecDeque::new()));
    let renames_hook = renames.clone();
    backend.on_rename(move |_, _, title| {
        let (tx, rx) = oneshot::channel();
        renames_hook.borrow_mut().push_back((title, tx));
        Box::pin(async move { rx.await.unwrap_or_else(|_| Err("dropped".into())) })
    });

    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
    });

    // Trigger rename("A") then rename("B") while both are in flight.
    act(cx, handle, &workbench, |wb, window, cx| {
        let editor = wb.editor().unwrap().clone();
        editor.update(cx, |ed, cx| {
            ed.title
                .update(cx, |t, cx| t.set_value("A".to_owned(), window, cx));
            ed.save_now(cx);
            ed.title
                .update(cx, |t, cx| t.set_value("B".to_owned(), window, cx));
            ed.save_now(cx);
        });
    });

    let (first_title, first_tx) = renames.borrow_mut().pop_front().expect("first rename");
    let (second_title, second_tx) = renames.borrow_mut().pop_front().expect("second rename");
    assert_eq!(first_title, "A");
    assert_eq!(second_title, "B");

    // Newer rename("B") settles first, then older rename("A") settles late.
    second_tx.send(Ok(())).unwrap();
    cx.run_until_parked();
    first_tx.send(Ok(())).unwrap();
    cx.run_until_parked();

    // Calling save_now() again must NOT dispatch a redundant rename("B"):
    // synced_title must still be "B", not reverted to "A".
    act(cx, handle, &workbench, |wb, _, cx| {
        let editor = wb.editor().unwrap().clone();
        editor.update(cx, |ed, cx| ed.save_now(cx));
    });
    assert!(
        renames.borrow().is_empty(),
        "stale rename(\"A\") must not revert synced_title and trigger a spurious rename(\"B\")"
    );
}
