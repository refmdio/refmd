//! Headless tests of tabs and panes, the command palette, keyboard
//! shortcuts, rendered editing, and presence.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::stream::{LocalBoxStream, StreamExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Entity, EntityInputHandler as _,
    SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::commands::{Command, parse};
use super::layout::{Axis, Mode};
use super::workbench::{Hooks, Workbench};
use super::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, PresenceUpdate, Reply, SearchItem,
    WorkspaceItem,
};

const WORKSPACE: ItemId = ItemId([1; 16]);
const ALPHA: ItemId = ItemId([2; 16]);
const BETA: ItemId = ItemId([3; 16]);

fn now<T: 'static>(value: T) -> Reply<T> {
    Box::pin(futures::future::ready(Ok(value)))
}

/// A backend that answers at once and remembers what it was asked.
struct Memory {
    documents: RefCell<Vec<DocumentItem>>,
    texts: RefCell<BTreeMap<ItemId, String>>,
    settings: RefCell<BTreeMap<String, String>>,
    /// The selections this device sent.
    sent: RefCell<Vec<(ItemId, usize, usize)>>,
    opened: RefCell<Vec<ItemId>>,
    events: RefCell<Option<futures::channel::mpsc::UnboundedReceiver<BackendEvent>>>,
    presence: RefCell<Option<futures::channel::mpsc::UnboundedReceiver<PresenceUpdate>>>,
}

struct Senders {
    events: UnboundedSender<BackendEvent>,
    presence: UnboundedSender<PresenceUpdate>,
}

impl Memory {
    fn new() -> (Rc<Self>, Senders) {
        let (events, event_receiver) = unbounded();
        let (presence, presence_receiver) = unbounded();
        let document = |resource, title: &str| DocumentItem {
            resource,
            title: title.into(),
            kind: refmd_model::KIND_MARKDOWN.into(),
            parent: None,
            trashed: None,
        };
        let memory = Self {
            documents: RefCell::new(vec![document(ALPHA, "Alpha"), document(BETA, "Beta")]),
            texts: RefCell::new(BTreeMap::from([
                (
                    ALPHA,
                    "# Alpha\n\nFirst paragraph\n\n- one\n- two".to_owned(),
                ),
                (BETA, "Beta text".to_owned()),
            ])),
            settings: RefCell::default(),
            sent: RefCell::default(),
            opened: RefCell::default(),
            events: RefCell::new(Some(event_receiver)),
            presence: RefCell::new(Some(presence_receiver)),
        };
        (Rc::new(memory), Senders { events, presence })
    }

    /// Takes the streams again, for a second workbench.
    fn reset_streams(&self) -> Senders {
        let (events, event_receiver) = unbounded();
        let (presence, presence_receiver) = unbounded();
        *self.events.borrow_mut() = Some(event_receiver);
        *self.presence.borrow_mut() = Some(presence_receiver);
        Senders { events, presence }
    }

    fn text(&self, resource: ItemId) -> String {
        self.texts
            .borrow()
            .get(&resource)
            .cloned()
            .unwrap_or_default()
    }
}

impl Backend for Memory {
    fn label(&self) -> SharedString {
        "memory.example".into()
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
        now(self.documents.borrow().clone())
    }

    fn document_text(&self, _: ItemId, resource: ItemId) -> Reply<String> {
        now(self.text(resource))
    }

    fn search(&self, _: String) -> Reply<Vec<SearchItem>> {
        now(Vec::new())
    }

    fn create_workspace(&self, _: String) -> Reply<ItemId> {
        now(WORKSPACE)
    }

    fn create_document(
        &self,
        _: ItemId,
        title: String,
        kind: String,
        _: Option<ItemId>,
    ) -> Reply<ItemId> {
        let resource = ItemId([10 + self.documents.borrow().len() as u8; 16]);
        self.documents.borrow_mut().push(DocumentItem {
            resource,
            title,
            kind,
            parent: None,
            trashed: None,
        });
        now(resource)
    }

    fn set_text(&self, _: ItemId, resource: ItemId, text: String) -> Reply<()> {
        self.texts.borrow_mut().insert(resource, text);
        now(())
    }

    fn rename(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
        now(())
    }

    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        Some(self.events.borrow_mut().take()?.boxed_local())
    }

    fn setting(&self, name: &str) -> Reply<Option<String>> {
        now(self.settings.borrow().get(name).cloned())
    }

    fn set_setting(&self, name: &str, value: String) -> Reply<()> {
        self.settings.borrow_mut().insert(name.to_owned(), value);
        now(())
    }

    fn open_presence(&self, _: ItemId, resource: ItemId) {
        self.opened.borrow_mut().push(resource);
    }

    fn send_presence(&self, _: ItemId, resource: ItemId, anchor: usize, head: usize) {
        self.sent.borrow_mut().push((resource, anchor, head));
    }

    fn take_presence(&self) -> Option<LocalBoxStream<'static, PresenceUpdate>> {
        Some(self.presence.borrow_mut().take()?.boxed_local())
    }
}

impl crate::shared::manage::Manage for Memory {}

impl crate::shared::comments::Comments for Memory {}

impl Hooks for Memory {
    type Extra = ();

    fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}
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

#[gpui_kit::test]
fn tabs_split_move_close_and_return_after_a_restart(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
        // Opening a document again shows its tab.
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(
            wb.layout().active_tab().unwrap().document(),
            Some((WORKSPACE, ALPHA))
        );
        // The workbench's open document is the focused tab's.
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
    });

    // The default shortcut splits the pane, showing the same document.
    press(cx, handle, "ctrl-\\");
    assert_eq!(
        panes(cx, &workbench),
        [vec!["Alpha", "Beta"], vec!["Alpha"]]
    );
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_in_new_tab(BETA, window, cx);
        wb.run_command(Command::PreviousTab, window, cx);
        wb.set_mode(Mode::Rendered, window, cx);
        wb.run_command(Command::FocusPreviousPane, window, cx);
        wb.run_command(Command::MoveTabToNextPane, window, cx);
    });
    // Alpha was open in the second pane already; the first keeps Beta.
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.split(Axis::Column, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    assert_eq!(panes(cx, &workbench).len(), 3);

    // Closing every tab of a pane closes the pane.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::CloseTab, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    let saved = cx.read(|cx| workbench.read(cx).layout().to_json());
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(backend.settings.borrow().get("layout"), Some(&saved));

    // A new workbench, as after a restart, shows the same panes, tabs, and
    // modes.
    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
    let _senders = backend.reset_streams();
    let (handle, restored) = open(cx, &backend);
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(panes(cx, &restored), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    cx.read(|cx| {
        let wb = restored.read(cx);
        assert_eq!(wb.layout().to_json(), saved);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
        assert!(wb.active_tab().unwrap().rendered.is_some());
        assert_eq!(wb.editing.open_count(), 3);
    });
}

#[gpui_kit::test]
fn the_palette_runs_commands_and_shortcuts_can_be_changed(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });

    // The palette finds a command by scattered letters and runs it.
    press(cx, handle, "ctrl-p");
    cx.update_window(handle, |_, window, cx| {
        window.input("splt rght", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench).len(), 2);

    // Shortcuts need a modifier; a shortcut in use moves only on request.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::KeyboardShortcuts, window, cx)
    });
    let view = cx.read(|cx| {
        workbench
            .read(cx)
            .editing
            .shortcuts
            .as_ref()
            .and_then(|view| view.upgrade())
            .unwrap()
    });
    cx.update(|cx| view.update(cx, |view, cx| view.start_recording(Command::SplitDown, cx)));
    press(cx, handle, "j");
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(view.is_recording());
        assert!(view.message().unwrap().contains("Ctrl, Alt, or Cmd"));
    });
    press(cx, handle, "ctrl-n");
    cx.read(|cx| {
        let message = view.read(cx).message().unwrap().to_string();
        assert!(message.ends_with("is used by New document."), "{message}");
    });
    cx.update(|cx| view.update(cx, |view, cx| view.replace(cx)));
    cx.run_until_parked();
    let shortcut = parse("ctrl-n").unwrap();
    cx.read(|cx| {
        let keymap = &workbench.read(cx).editing.keymap;
        assert_eq!(keymap.command_for(&shortcut), Some(Command::SplitDown));
        assert_eq!(keymap.shortcut(Command::NewDocument), None);
    });
    assert!(backend.settings.borrow()["keymap"].contains("split_down"));

    // The changed shortcut acts in the workbench at once.
    act(cx, handle, &workbench, |wb, window, cx| {
        window.close_dialog(cx);
        window.focus(&wb.focus, cx);
    });
    let documents = backend.documents.borrow().len();
    press(cx, handle, "ctrl-n");
    assert_eq!(panes(cx, &workbench).len(), 3);
    assert_eq!(backend.documents.borrow().len(), documents);
}

#[gpui_kit::test]
fn rendered_editing_edits_blocks_as_markdown(cx: &mut TestAppContext) {
    init(cx);
    let (backend, senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    // A document opens in rendered editing, as the settings say.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });
    let rendered = cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        wb.active_tab().unwrap().rendered.clone().unwrap()
    });
    cx.read(|cx| {
        let rendered = rendered.read(cx);
        assert_eq!(rendered.units().len(), 6);
        assert_eq!(rendered.active_range(), None);
    });

    // Clicking a rendered block shows its Markdown with the caret at its end.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input(" more", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        "# Alpha\n\nFirst paragraph more\n\n- one\n- two"
    );

    // The arrow keys move line by line (including blank lines).
    press(cx, handle, "up");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "# Alpha");
    });

    // A change from others waits while an input method composes, and is
    // kept when the composition ends.
    cx.update_window(handle, |_, window, cx| {
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "か", None, window, cx)
        });
    })
    .unwrap();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "# Alpha\n\nFirst paragraph more\n\n- one\n- two\n- three".into(),
    );
    senders
        .events
        .unbounded_send(BackendEvent::Changed {
            workspaces: vec![WORKSPACE],
            documents: vec![(WORKSPACE, ALPHA)],
            account: false,
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx);
        assert!(input.is_composing());
        assert_eq!(input.value().as_ref(), "# Alphaか");
    });
    cx.update_window(handle, |_, window, cx| {
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "か", window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        "# Alphaか\n\nFirst paragraph more\n\n- one\n- two\n- three"
    );
    cx.read(|cx| assert_eq!(rendered.read(cx).units().len(), 7));

    // Escape shows every block rendered again; the preview and the source
    // show the same text.
    press(cx, handle, "escape");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_range(), None));
    press(cx, handle, "enter");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "# Alphaか");
    });
    press(cx, handle, "escape");
    // Ctrl+E reads the document, and edits it again.
    press(cx, handle, "ctrl-e");
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Preview)));
    press(cx, handle, "ctrl-e");
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        let body = wb.editor().unwrap().read(cx).body().read(cx).value();
        assert!(body.starts_with("# Alphaか"));
    });
}

#[gpui_kit::test]
fn others_carets_show_and_this_device_s_are_sent(cx: &mut TestAppContext) {
    init(cx);
    let (backend, senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(0, false, window, cx));
    });
    assert_eq!(*backend.opened.borrow(), [BETA]);

    // This device's caret is sent when it moves.
    press(cx, handle, "end");
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(backend.sent.borrow().last(), Some(&(BETA, 9, 9)));

    // Another person's selection is drawn with their name and color.
    senders
        .presence
        .unbounded_send(PresenceUpdate {
            workspace: WORKSPACE,
            resource: BETA,
            device: "d1".into(),
            person: crate::shared::model::Person::Member {
                account: ItemId([7; 16]),
                email: Some("ana@example.com".into()),
            },
            anchor: 0,
            head: 4,
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let trigger = ElementId::NamedInteger("present".into(), 1);
        assert!(window.find(trigger.clone()).visible());
        window.click(trigger, cx);
        window.render_frame(cx);
        assert!(window.find("present-list").visible());
    })
    .unwrap();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let carets = wb.carets((WORKSPACE, BETA));
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].name, "ana@example.com");
        // The selection is tinted; the caret is a bar with a user badge at its end.
        let editor = wb.editor().unwrap().read(cx);
        assert_eq!(editor.presence_ranges(cx), vec![0..4_usize]);
        let carets = editor.carets();
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].at, 4);
        assert_eq!(carets[0].name.as_ref(), "ana@example.com");
        let rendered = wb.active_tab().unwrap().rendered.as_ref().unwrap().read(cx);
        let at = rendered.input().read(cx).range_to_bounds(&(4..4)).unwrap();
        assert_eq!(at.size.width, gpui_kit::px(0.));
        assert!(at.size.height > gpui_kit::px(0.));
    });

    // After a few seconds, the inline caret badge hides while the caret and
    // collaborator list entry stay active.
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let carets = wb.carets((WORKSPACE, BETA));
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].name, "ana@example.com");
        assert!(!carets[0].show_label);
        let editor = wb.editor().unwrap().read(cx);
        assert_eq!(editor.carets().len(), 1);
        assert!(editor.carets()[0].name.is_empty());
    });

    // Rendered editing draws it too; a caret not repeated disappears.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(45));
    cx.run_until_parked();
    cx.read(|cx| assert!(workbench.read(cx).carets((WORKSPACE, BETA)).is_empty()));
}

#[gpui_kit::test]
fn links_to_documents_go_in_at_the_caret(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    let link = format!("[Beta]({})", super::links::document_link(WORKSPACE, BETA));

    // Typing `[[` in Source mode opens the document link picker; Escape closes
    // it and typing `[[` again lets you narrow and insert the link.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        let last = rendered.read(cx).units().len() - 1;
        rendered.update(cx, |rendered, cx| {
            rendered.edit_unit(last, true, window, cx);
        });
    });
    cx.update_window(handle, |_, window, cx| window.input(" see [[", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.input("Bet", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        format!("# Alpha\n\nFirst paragraph\n\n- one\n- two see {link}")
    );

    // The command does the same in the block being edited in rendered
    // editing.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::LinkToDocument, window, cx)
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        format!("# Alpha\n\nFirst paragraph{link}\n\n- one\n- two see {link}")
    );
}

/// Enter continues and ends Markdown lists, Tab and Shift+Tab indent and
/// outdent items, each as one undoable edit; Escape still leaves the text,
/// and nothing happens while an input method composes.
#[gpui_kit::test]
fn the_source_continues_lists_and_indents_items(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    let body = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .active_tab()
                .unwrap()
                .editor
                .read(cx)
                .body()
                .clone()
        })
    };
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        let last = rendered.read(cx).units().len() - 1;
        rendered.update(cx, |rendered, cx| {
            rendered.edit_unit(last, true, window, cx);
        });
    });
    let text = |cx: &mut TestAppContext| body(cx).read_with(cx, |body, _| body.value().to_string());
    let start = text(cx);
    assert!(start.ends_with("- two"), "{start:?}");

    press(cx, handle, "enter");
    assert_eq!(text(cx), format!("{start}\n- "));
    // One undo takes the whole continuation back.
    press(cx, handle, "secondary-z");
    assert_eq!(text(cx), start);

    press(cx, handle, "enter");
    cx.update_window(handle, |_, window, cx| window.input("three", cx))
        .unwrap();
    press(cx, handle, "tab");
    assert_eq!(text(cx), format!("{start}\n  - three"));
    press(cx, handle, "shift-tab");
    assert_eq!(text(cx), format!("{start}\n- three"));
    // Enter in the empty item that follows ends the list.
    press(cx, handle, "enter enter");
    assert_eq!(text(cx), format!("{start}\n- three\n"));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(backend.text(ALPHA), format!("{start}\n- three\n"));

    // While text is composed, Enter is the input method's.
    act(cx, handle, &workbench, |wb, window, cx| {
        let input = wb
            .active_tab()
            .unwrap()
            .rendered
            .as_ref()
            .unwrap()
            .read(cx)
            .input()
            .clone();
        input.update(cx, |input, cx| {
            let end = input.value().len();
            input.set_selected_range(end..end, cx);
            input.replace_text_in_range(None, "- ", window, cx);
            input.replace_and_mark_text_in_range(None, "に", None, window, cx);
            assert!(input.is_composing());
        });
    });
    press(cx, handle, "enter");
    assert!(!text(cx).contains("に\n- "), "{:?}", text(cx));

    // Escape leaves the text for the controls before it (WCAG 2.1.2).
    press(cx, handle, "escape escape");
    let input = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .as_ref()
            .unwrap()
            .read(cx)
            .input()
            .clone()
    });
    let focused = cx
        .update_window(handle, |_, window, cx| {
            gpui_kit::Focusable::focus_handle(&input, cx).is_focused(window)
        })
        .unwrap();
    assert!(!focused);
}

/// In rendered editing, the list block being edited as Markdown takes
/// Enter, Tab, and Shift+Tab as the source does.
#[gpui_kit::test]
fn rendered_editing_continues_lists(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Rendered, window, cx);
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        // The last list item, with the caret at its end.
        rendered.update(cx, |rendered, cx| rendered.edit_unit(5, true, window, cx));
    });
    let block = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let rendered = workbench
                .read(cx)
                .active_tab()
                .unwrap()
                .rendered
                .clone()
                .unwrap();
            rendered.read(cx).input().read(cx).value().to_string()
        })
    };
    assert_eq!(block(cx), "- two");
    // Pressing Enter creates a new list item line; previous items render and
    // only the new `- ` line stays active.
    press(cx, handle, "enter");
    assert_eq!(block(cx), "- ");
    press(cx, handle, "tab");
    assert_eq!(block(cx), "  - ");
    press(cx, handle, "shift-tab");
    assert_eq!(block(cx), "- ");
    press(cx, handle, "enter");
    assert_eq!(block(cx), "");
    // One undo takes the end of the list back.
    press(cx, handle, "secondary-z");
    assert_eq!(block(cx), "- ");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        "# Alpha\n\nFirst paragraph\n\n- one\n- two\n- "
    );
}

/// Enter in the title goes on to the text without putting a line break in
/// it: the keystroke ends at the title.
#[gpui_kit::test]
fn enter_in_the_title_goes_to_the_text_unchanged(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        let editor = wb.active_tab().unwrap().editor.clone();
        let title = editor.read(cx).title_input().clone();
        title.update(cx, |title, cx| title.focus(window, cx));
    });
    let text = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let editor = workbench.read(cx).active_tab().unwrap().editor.clone();
            editor.read(cx).body().read(cx).value().to_string()
        })
    };
    let before = text(cx);
    let title_focused = cx
        .update_window(handle, |_, window, cx| {
            let editor = workbench.read(cx).active_tab().unwrap().editor.clone();
            let title = editor.read(cx).title_input().clone();
            gpui_kit::Focusable::focus_handle(&title, cx).is_focused(window)
        })
        .unwrap();
    assert!(title_focused);
    // As a browser delivers it: an Enter the page leaves unhandled goes on
    // as the browser's line break, which the web client dispatches as Enter
    // again in a later event, to whatever has focus by then.
    let enter = gpui_kit::Keystroke::parse("enter").unwrap();
    let unhandled = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .dispatch_event(
                    gpui_kit::PlatformInput::KeyDown(gpui_kit::KeyDownEvent {
                        keystroke: enter.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                )
                .propagate
        })
        .unwrap();
    cx.run_until_parked();
    if unhandled {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_keystroke(enter, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(handle, |_, window, cx| window.input("x", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(text(cx), format!("x{before}"));
}

#[test]
fn only_a_typed_pair_of_brackets_opens_the_picker() {
    use super::doclinks::typed_wiki_open;
    assert!(typed_wiki_open("see [[", 6..6));
    assert!(!typed_wiki_open("see [[[", 7..7));
    assert!(!typed_wiki_open("see [[x", 7..7));
    assert!(!typed_wiki_open("see [[", 4..6), "a selection");
}

/// The new tab button opens an empty tab that offers to create a document
/// or go to one; the document opened next shows in it.
#[gpui_kit::test]
fn the_new_tab_button_opens_an_empty_tab(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("new-tab", 1u64), cx);
        window.render_frame(cx);
        assert!(window.find("empty-go-to").visible());
        assert!(window.try_find("document-editor").is_none());
    })
    .unwrap();
    assert_eq!(panes(cx, &workbench), [["Alpha", ""]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
}

/// Closing the last tab leaves a new tab, as a browser's window does, whose
/// first command, New document, has focus.
#[gpui_kit::test]
fn closing_the_last_tab_leaves_a_new_tab(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [["Alpha"]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::CloseTab, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [[""]]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("empty-new-note").focused(), Some(true));
    })
    .unwrap();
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

/// A tab dragged before another moves there; dragged near the edge of a
/// pane it opens in a new pane on that side; a document dragged from the
/// file tree onto a pane's tabs opens there.
#[gpui_kit::test]
fn tabs_and_documents_go_where_they_are_dragged(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, point, px};
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
    let tab = |pane: u64, index: u64| ElementId::NamedInteger(format!("tab-{pane}").into(), index);

    // Beta before Alpha.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(1, 1)).bounds().center();
        let alpha = window.find(tab(1, 0)).bounds();
        drag(
            window,
            from,
            point(alpha.left() + px(6.), alpha.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);

    // Alpha to the right edge of the pane: a new pane on the right.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(1, 1)).bounds().center();
        let body = window
            .find(ElementId::NamedInteger("pane-drop".into(), 1))
            .bounds();
        drag(
            window,
            from,
            point(body.right() - px(10.), body.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha"]]);
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
        assert_eq!(wb.drop_target(), None);
    });

    // Alpha back among the first pane's tabs, after Beta; its pane closes.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(2, 0)).bounds().center();
        let beta = window.find(tab(1, 0)).bounds();
        drag(
            window,
            from,
            point(beta.right() - px(6.), beta.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);
}

/// A tab's menu moves it as dragging does, for those who do not drag
/// (WCAG 2.5.7).
#[gpui_kit::test]
fn a_tabs_menu_moves_it_without_dragging(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    use gpui_kit::{ElementId, MouseButton};
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
    });
    let choose = |cx: &mut TestAppContext, index: u64, label: &str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let tab = window
                .find(ElementId::NamedInteger("tab-1".into(), index))
                .bounds()
                .center();
            window.pointer_down(tab, MouseButton::Right, cx);
            window.pointer_up(tab, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let item = window
                .find_all_by_label(label)
                .into_iter()
                .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
                .expect("the menu item")
                .bounds()
                .center();
            window.pointer_down(item, MouseButton::Left, cx);
            window.pointer_up(item, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    choose(cx, 0, &crate::i18n::tr("tabs.move_right"));
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);
    choose(cx, 1, &crate::i18n::tr("command.split_right"));
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha"]]);
}

/// A document dragged from the file tree into the text of the document a
/// pane edits is linked where it is dropped, in the source and in a
/// rendered block.
#[gpui_kit::test]
fn a_document_dropped_in_the_text_is_linked_there(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
    });
    let beta_row = |window: &mut gpui_kit::Window| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some("Beta"))
            .expect("the row")
            .bounds()
            .center()
    };
    // Onto the start of the source's first line.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = beta_row(window);
        let text = window
            .find_by_label(&crate::i18n::tr("editor.text"))
            .bounds();
        let to = gpui_kit::point(
            text.left() + gpui_kit::px(4.),
            text.top() + gpui_kit::px(8.),
        );
        drag(window, from, to, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let text = backend.text(ALPHA);
    assert!(text.starts_with("[Beta]("), "{text}");
    assert!(
        text.ends_with("# Alpha\n\nFirst paragraph\n\n- one\n- two"),
        "{text}"
    );

    // Onto a rendered block: at its end.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = beta_row(window);
        let block = window
            .find(gpui_kit::ElementId::NamedInteger(
                "rendered-block".into(),
                2,
            ))
            .bounds()
            .center();
        drag(window, from, block, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let text = backend.text(ALPHA);
    assert!(text.contains("First paragraph[Beta]("), "{text}");
}

/// With documents opening as a split view, a document shows as plain
/// Markdown with the view in a pane to its right, which follows the
/// documents the plain pane shows; a document
/// chosen in the view opens in the plain pane. Shown otherwise, the view
/// stops following, and the next document opened gets a new view.
#[gpui_kit::test]
fn a_split_view_shows_plain_markdown_and_the_view_that_follows_it(cx: &mut TestAppContext) {
    use super::layout::OpenMode;
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Split, cx);
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(
        backend
            .settings
            .borrow()
            .get("open_mode")
            .map(String::as_str),
        Some("split")
    );
    let modes = |cx: &TestAppContext| {
        cx.read(|cx| {
            let wb = workbench.read(cx);
            wb.layout()
                .panes()
                .iter()
                .map(|pane| pane.active_tab().map(|tab| (tab.mode, tab.document())))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
            Some((Mode::Preview, Some((WORKSPACE, ALPHA)))),
        ]
    );
    // Focus stays on the plain Markdown.
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Source)));

    // Another document shows in both; chosen in the view, it opens in the
    // plain pane.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx);
    });
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, BETA)))),
            Some((Mode::Preview, Some((WORKSPACE, BETA)))),
        ]
    );
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::FocusNextPane, window, cx);
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
            Some((Mode::Preview, Some((WORKSPACE, ALPHA)))),
        ]
    );
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.layout().focused, wb.layout().panes()[0].id);
    });

    // The pairing is kept with the layout.
    let restored = cx.read(|cx| {
        super::layout::Layout::from_json(&workbench.read(cx).layout().to_json()).unwrap()
    });
    assert_eq!(restored.pairs().len(), 1);

    // The view shown as plain Markdown no longer follows.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::FocusNextPane, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        wb.run_command(Command::FocusPreviousPane, window, cx);
        wb.open_document(BETA, window, cx);
    });
    // The next document shows with a new view beside its pane, and the old
    // view keeps its document.
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, BETA)))),
            Some((Mode::Preview, Some((WORKSPACE, BETA)))),
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
        ]
    );
}

#[gpui_kit::test]
fn split_view_toggles_unlinks_and_drops_independently(cx: &mut TestAppContext) {
    use super::dragging::{DraggedItem, DropTarget};
    use super::layout::OpenMode;
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Split, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let (leader, follower) = cx.read(|cx| {
        let panes = workbench.read(cx).layout().panes();
        assert_eq!(panes.len(), 2);
        (panes[0].id, panes[1].id)
    });

    // Dropping another document onto the linked follower pane unlinks it and
    // leaves the leader pane untouched (and does not spawn a third pane).
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.drag_over(
            DropTarget::Pane {
                pane: follower,
                side: None,
            },
            true,
            cx,
        );
        wb.drop_item(
            &DraggedItem {
                resource: BETA,
                title: "Beta".into(),
                folder: false,
            },
            window,
            cx,
        );
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let panes = wb.layout().panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(
            panes[0].active_tab().and_then(super::layout::Tab::document),
            Some((WORKSPACE, ALPHA))
        );
        assert_eq!(
            panes[1].active_tab().and_then(super::layout::Tab::document),
            Some((WORKSPACE, BETA))
        );
        assert!(wb.layout().leader_of(follower).is_none());
    });

    // Re-opening split view on the leader pane shows the unlink button on the
    // follower, and running SplitView again toggles the follower closed.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.focus_pane(leader, window, cx);
        wb.run_command(Command::SplitView, window, cx);
    });
    let new_follower = cx.read(|cx| workbench.read(cx).layout().follower_of(leader).unwrap());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find(ElementId::NamedInteger(
                    "unlink-pane".into(),
                    u64::from(new_follower.0)
                ))
                .visible()
        );
    })
    .unwrap();
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::SplitView, window, cx);
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.layout().follower_of(leader).is_none());
        assert!(wb.layout().pane(new_follower).is_none());
    });
}

/// How documents open is chosen in the settings' Editor page, and kept.
#[gpui_kit::test]
fn the_open_mode_is_chosen_in_the_settings(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("settings.editor"), cx);
        crate::shared::choose_menu_item(
            window,
            "open-mode",
            &crate::i18n::tr("tabs.split_view"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            workbench.read(cx).editing.open_mode,
            super::layout::OpenMode::Split
        )
    });
    assert_eq!(
        backend
            .settings
            .borrow()
            .get("open_mode")
            .map(String::as_str),
        Some("split")
    );
}

/// Plain Markdown hides line numbers in single Source view and shows them in
/// Split view, with a transparent gutter background in every theme.
#[gpui_kit::test]
fn plain_markdown_has_line_numbers(cx: &mut TestAppContext) {
    init(cx);
    cx.update(super::code_colors::keep);
    for mode in [
        gpui_kit::component::ThemeMode::Light,
        gpui_kit::component::ThemeMode::Dark,
    ] {
        cx.update(|cx| gpui_kit::component::Theme::change(mode, None, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let theme = gpui_kit::component::Theme::global(cx);
            let gutter = theme.highlight_theme.style.editor_gutter_background;
            assert_eq!(gutter.map(|color| color.a), Some(0.));
        });
    }
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
    });
    // Single Source view: no line-number gutter.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("source-line-gutter".into(), 1))
                .is_none(),
            "expected no gutter in single Source view"
        );
    })
    .unwrap();
    // Split view: line-number gutter is shown.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.split_view(window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("source-line-gutter".into(), 1))
                .is_some(),
            "expected gutter in Split view"
        );
    })
    .unwrap();
}

/// How documents open applies to a document opened anew: one the pane has
/// a tab of shows as it was left when it is opened again, as from the
/// file tree or a link.
#[gpui_kit::test]
fn a_document_open_already_keeps_how_it_shows(cx: &mut TestAppContext) {
    use super::layout::OpenMode;
    init(cx);
    let (backend, _senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Plain, cx);
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
        wb.new_tab(window, cx);
        wb.open_document(BETA, window, cx);
    });
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Source)));
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(
            wb.layout().active_tab().and_then(|tab| tab.document()),
            Some((WORKSPACE, ALPHA))
        );
        assert_eq!(wb.mode(), Some(Mode::Preview), "ALPHA shows as it was left");
        assert_eq!(wb.layout().focused_pane().tabs.len(), 2);
    });
}

/// Resting the pointer on a link to a document in the view shows the
/// document in a card under it, which stays while the pointer moves onto
/// it, and closes on Escape, or once the pointer has left the link and the
/// card (F-ORG-3, WCAG 1.4.13).
#[gpui_kit::test]
fn resting_on_a_document_link_previews_the_document(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{point, px};
    init(cx);
    let (backend, _senders) = Memory::new();
    let link = super::links::document_link(WORKSPACE, BETA);
    backend.texts.borrow_mut().insert(
        ALPHA,
        format!("[Beta link]({link}) and more words after it"),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    let rest = |cx: &mut TestAppContext, at| {
        cx.update_window(handle, |_, window, cx| window.pointer_move(at, None, cx))
            .unwrap();
        cx.run_until_parked();
    };
    let shown = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .link_preview
                .as_ref()
                .is_some_and(|preview| preview.shown && preview.target == (WORKSPACE, BETA))
        })
    };
    let wait = |cx: &mut TestAppContext, millis| {
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };

    // Where the link is: the pointer sweeps the preview content until it rests on it.
    let area = cx
        .update_window(handle, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            window.find("preview-content").bounds()
        })
        .unwrap();
    let pending = |cx: &mut TestAppContext| cx.read(|cx| workbench.read(cx).link_preview.is_some());
    let mut on_link = None;
    'sweep: for dy in (0..400).step_by(6) {
        for dx in (0..240).step_by(12) {
            let at = point(area.left() + px(dx as f32), area.top() + px(dy as f32));
            rest(cx, at);
            if pending(cx) {
                on_link = Some(at);
                break 'sweep;
            }
        }
    }
    let on_link = on_link.expect("a point on the link");
    rest(cx, on_link + point(px(1.), px(0.)));
    assert!(!shown(cx), "not before the pointer has rested");
    wait(cx, 500);
    assert!(shown(cx), "the preview shows after a rest on the link");
    let card = cx
        .update_window(handle, |_, window, _| {
            use gpui_kit::test::TestWindowExt as _;
            window.find("link-preview").bounds()
        })
        .unwrap();
    assert!(card.top() > on_link.y, "the card is under the link");
    let loaded = cx.read(|cx| {
        workbench
            .read(cx)
            .link_preview
            .as_ref()
            .is_some_and(|preview| preview.loaded())
    });
    assert!(loaded, "the card shows the linked document");

    // The pointer moves onto the card, and the card stays.
    rest(cx, card.center());
    wait(cx, 500);
    assert!(shown(cx), "the card stays while the pointer is on it");

    // Escape closes it.
    cx.update_window(handle, |_, window, cx| window.key_down("escape", false, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(!shown(cx), "Escape closes the card");

    // Shown again, it closes once the pointer has left the link and the card.
    rest(cx, on_link);
    rest(cx, on_link + point(px(1.), px(0.)));
    wait(cx, 500);
    assert!(shown(cx));
    rest(cx, point(px(5.), px(5.)));
    wait(cx, 100);
    assert!(
        shown(cx),
        "not at once: the pointer may be on its way to the card"
    );
    wait(cx, 400);
    assert!(!shown(cx), "closed once the pointer stayed away");
}

/// Front matter shows as the document's properties in the view and in
/// rendered editing, where clicking it edits it as Markdown (F-EDIT-8).
#[gpui_kit::test]
fn front_matter_shows_as_properties(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    init(cx);
    let (backend, _senders) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "---\ntags: [work, idea]\ndraft: true\n---\n# Alpha\n\nBody".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("properties").is_some(),
            "the view shows properties"
        );
    })
    .unwrap();

    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    cx.read(|cx| {
        let rendered = rendered.read(cx);
        assert_eq!(
            rendered.units()[0].kind,
            super::rendered_markdown::LiveUnitKind::FrontMatter
        );
        assert_eq!(
            rendered.units()[1].kind,
            super::rendered_markdown::LiveUnitKind::Heading(1)
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("properties").is_some(),
            "rendered editing shows properties"
        );
    })
    .unwrap();
    // In Live Preview, valid frontmatter stays an interactive Properties widget
    // (never expanding into raw `---` YAML).
    act(cx, handle, &workbench, |wb, window, cx| {
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(0, true, window, cx));
    });
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_range(), None);
    });

    // Toggling the `draft` checkbox edits ONLY that entry surgically in YAML.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(ElementId::NamedInteger("prop-checkbox".into(), 1), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let text = rendered.read(cx).text();
        assert!(
            text.contains("tags: [work, idea]\ndraft: false\n---"),
            "unexpected frontmatter after checkbox toggle: {text:?}"
        );
    });

    // Adding a property via "+ Add property" inserts cleanly before `---`.
    cx.update_window(handle, |_, window, cx| {
        window.click("properties-add-button", cx);
        window.render_frame(cx);
        window.input("author", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let text = rendered.read(cx).text();
        assert!(
            text.contains("draft: false\nauthor:\n---"),
            "unexpected frontmatter after add property: {text:?}"
        );
    });

    // Switching to Source mode shows raw YAML frontmatter lines + scaled headings.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Source, window, cx);
    });
    cx.read(|cx| {
        let r = rendered.read(cx);
        assert_eq!(r.display_mode(), super::rendered::DisplayMode::Source);
        assert_eq!(
            r.units()[0].kind,
            super::rendered_markdown::LiveUnitKind::FrontMatterLine { is_delimiter: true }
        );
        assert_eq!(
            r.units()[1].kind,
            super::rendered_markdown::LiveUnitKind::FrontMatterLine {
                is_delimiter: false
            }
        );
        assert!(
            r.units()
                .iter()
                .any(|u| u.kind == super::rendered_markdown::LiveUnitKind::Heading(1))
        );
    });
}

#[gpui_kit::test]
fn cursor_navigation_moves_smoothly_between_body_properties_and_title(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "---\ntags: [work]\ndraft: true\nauthor: Alice\n---\n\n# Body Heading".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });
    let (rendered, title_input) = cx.read(|cx| {
        let tab = workbench.read(cx).active_tab().unwrap();
        (
            tab.rendered.clone().unwrap(),
            tab.editor.read(cx).title_input().clone(),
        )
    });

    // Start editing the first body unit (`# Body Heading`) at column 0.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| {
            let body_idx = r
                .units()
                .iter()
                .position(|u| u.kind == super::rendered_markdown::LiveUnitKind::Heading(1))
                .unwrap();
            r.edit_unit(body_idx, false, window, cx);
        });
    });

    // Up from `# Body Heading` moves to the blank line above it, then Up again
    // enters the last property row (`author`), climbing through `draft` -> `tags`
    // -> inline Title.
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_range(), None);
        assert_eq!(rendered.read(cx).props_input_value(cx), "author");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "draft");
    });
    // Tab moves from `draft` key to `draft` checkbox; Space toggles it in YAML!
    press(cx, handle, "tab");
    press(cx, handle, "space");
    cx.read(|cx| {
        assert!(
            rendered.read(cx).text().contains("draft: false"),
            "Space on focused checkbox property must toggle it: {:?}",
            rendered.read(cx).text()
        );
    });
    // Shift+Tab returns to `draft` key; Up -> `tags` -> Up -> inline Title!
    press(cx, handle, "shift-tab");
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "tags");
    });
    press(cx, handle, "up");
    cx.update_window(handle, |_, window, cx| {
        assert!(
            title_input.focus_handle(cx).is_focused(window),
            "pressing Up from top property row must focus inline Title"
        );
    })
    .unwrap();

    // Down from inline Title enters first property (`tags`), then Down ->
    // `draft` -> `author` -> first body unit (blank line) -> `# Body Heading`.
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "tags");
    });
    press(cx, handle, "down");
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "author");
    });
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Body Heading"
        );
    });

    // Left at offset 0 of `# Body Heading` -> blank line -> Left again enters
    // last property value (`Alice`).
    press(cx, handle, "left");
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "Alice");
    });

    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Source, window, cx);
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    });
    press(cx, handle, "up");
    cx.update_window(handle, |_, window, cx| {
        assert!(
            title_input.focus_handle(cx).is_focused(window),
            "pressing Up on line 0 in Source mode must focus inline Title"
        );
    })
    .unwrap();
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "---");
    });
}

/// Line-native Live Preview: blank lines split into a new active line,
/// Backspace/Delete merge adjacent lines, Left/Right cross line boundaries,
/// formatting shortcuts wrap selections, and clicking below appends a line.
#[gpui_kit::test]
fn rendered_live_preview_splits_merges_navigates_and_formats(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // 1. Typing `\n\n` at the end of a paragraph renders it and opens a fresh
    // empty active block below.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input("\n\n", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let r = rendered.read(cx);
        assert_eq!(r.input().read(cx).value().as_ref(), "");
        assert!(r.active_range().is_some());
    });

    // 2. Typing into the new block and pressing Backspace twice at offset 0
    // first removes the blank line, then merges back into the previous line.
    cx.update_window(handle, |_, window, cx| {
        window.input("Second", cx);
        window.render_frame(cx);
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..0, cx));
        });
    })
    .unwrap();
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "Second"
        );
    });
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraphSecond"
        );
    });

    // 3. Left at offset 0 crosses to the blank line then `# Alpha`, and Right
    // crosses back line by line.
    cx.update_window(handle, |_, _window, cx| {
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..0, cx));
        });
    })
    .unwrap();
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Alpha"
        );
    });
    press(cx, handle, "right");
    press(cx, handle, "right");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraphSecond"
        );
    });

    // 4. Inline formatting toggle (`**` bold) wraps and unwraps the selection.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..5, cx));
            assert!(r.toggle_format("**", window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "**First** paragraphSecond"
        );
    });

    // 5. Clicking the empty canvas tail appends a new paragraph at the end.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.append_block(window, cx));
        window.input("Tail note", cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert!(rendered.read(cx).text().ends_with("\n\nTail note"));
    });
}

/// Neovim mode inside Rendered (Live Preview) editing: Normal motions move
/// the active block across the document without typing into the Textarea,
/// Insert mode focuses the active block's input, and `<Esc>` returns to Normal.
#[gpui_kit::test]
fn rendered_editing_works_with_neovim_modes_and_motions(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use std::cell::RefCell;

    struct MockNvim {
        sent: RefCell<Vec<String>>,
        events: RefCell<Vec<super::nvim::NvimEvent>>,
        wakers: RefCell<Vec<futures::channel::mpsc::UnboundedSender<()>>>,
    }
    impl MockNvim {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                sent: RefCell::new(Vec::new()),
                events: RefCell::new(vec![super::nvim::NvimEvent::Ready]),
                wakers: RefCell::new(Vec::new()),
            })
        }
        fn push(&self, ev: super::nvim::NvimEvent) {
            self.events.borrow_mut().push(ev);
            for w in self.wakers.borrow().iter() {
                let _ = w.unbounded_send(());
            }
        }
    }
    impl super::nvim::NvimRuntime for MockNvim {
        fn is_ready(&self) -> bool {
            true
        }
        fn send_input(&self, keys: &str) {
            self.sent.borrow_mut().push(keys.to_owned());
        }
        fn sync_text(&self, _text: &str, _cursor: Option<(usize, usize)>) {}
        fn set_cursor(&self, _line: usize, _col: usize) {}
        fn set_clipboard(&self, _text: &str, _keys: Option<&str>) {}
        fn drain_events(&self) -> Vec<super::nvim::NvimEvent> {
            self.events.borrow_mut().drain(..).collect()
        }
        fn subscribe_wake(&self) -> futures::channel::mpsc::UnboundedReceiver<()> {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            if !self.events.borrow().is_empty() {
                let _ = tx.unbounded_send(());
            }
            self.wakers.borrow_mut().push(tx);
            rx
        }
    }

    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    let mock = MockNvim::new();
    let mock_rt: Rc<dyn super::nvim::NvimRuntime> = mock.clone();
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        wb.nvim.enabled = true;
        let editor = wb.active_tab().unwrap().editor.clone();
        editor.update(cx, |ed, cx| ed.set_nvim(Some(mock_rt), window, cx));
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        window.focus(&rendered.focus_handle(cx), cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Moving Neovim's cursor to line 2 (`First paragraph`) activates block 1
    // in Normal mode with focus staying on the rendered editor (not input).
    mock.push(super::nvim::NvimEvent::StateChanged(
        super::nvim::NvimState {
            mode: super::nvim::NvimMode::Normal,
            line: 2,
            col: 0,
            ..Default::default()
        },
    ));
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraph"
        );
    });

    // Pressing `j` in Normal mode forwards to Neovim without typing into input.
    press(cx, handle, "j");
    assert!(
        mock.sent.borrow().iter().any(|k| k == "j"),
        "Normal mode key should be forwarded to Neovim: {:?}",
        mock.sent.borrow()
    );
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraph"
        );
    });

    // Entering Insert mode focuses the active block's input; `<Esc>` flushes
    // and sends `<Esc>` to Neovim.
    mock.push(super::nvim::NvimEvent::StateChanged(
        super::nvim::NvimState {
            mode: super::nvim::NvimMode::Insert,
            line: 2,
            col: 15,
            ..Default::default()
        },
    ));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert!(
            rendered
                .read(cx)
                .input()
                .focus_handle(cx)
                .is_focused(window)
        );
    })
    .unwrap();
    press(cx, handle, "escape");
    assert!(
        mock.sent.borrow().iter().any(|k| k.contains("<Esc>")),
        "Escape in Insert mode should be forwarded to Neovim: {:?}",
        mock.sent.borrow()
    );
}

/// Clicking a rendered line must not shift the layout of following lines
/// (0px vertical jump) and must place the caret near the clicked column rather
/// than jumping to the end of the line.
#[gpui_kit::test]
fn rendered_click_has_zero_vertical_jump_and_accurate_caret(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{MouseButton, point, px};
    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    let (u3_before, u3_after) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let u2 = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 2))
                .unwrap()
                .bounds();
            let u3_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .unwrap()
                .bounds();
            // Click near the 5th character of unit 2 ("First paragraph").
            let click_pt = point(u2.origin.x + px(40.), u2.center().y);
            window.pointer_down(click_pt, MouseButton::Left, cx);
            window.pointer_up(click_pt, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let u3_after = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .unwrap()
                .bounds();
            (u3_before, u3_after)
        })
        .unwrap();
    cx.run_until_parked();
    let cursor = cx.read(|cx| rendered.read(cx).input().read(cx).cursor());
    let y_delta = (f32::from(u3_after.origin.y) - f32::from(u3_before.origin.y)).abs();
    assert!(
        y_delta <= 1.0,
        "clicking paragraph shifted following line by {y_delta}px (before={:?}, after={:?})",
        u3_before.origin.y,
        u3_after.origin.y
    );
    assert!(
        cursor > 0 && cursor < "First paragraph".len(),
        "clicking middle of line should place caret inside text, got cursor={cursor}"
    );

    // Clicking a Heading must also cause 0px vertical jump.
    cx.update_window(handle, |_, window, cx| {
        let u0 = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
            .unwrap()
            .bounds();
        let u1_before = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
            .unwrap()
            .bounds();
        window.pointer_down(u0.center(), MouseButton::Left, cx);
        window.pointer_up(u0.center(), MouseButton::Left, cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let u1_after = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
            .unwrap()
            .bounds();
        let h_delta = (f32::from(u1_after.origin.y) - f32::from(u1_before.origin.y)).abs();
        assert!(
            h_delta <= 1.0,
            "clicking heading shifted following line by {h_delta}px (before={:?}, after={:?})",
            u1_before.origin.y,
            u1_after.origin.y
        );
    })
    .unwrap();
}

/// Normal (non-Neovim) mode in Rendered editing supports Shift+Up/Down/Left/Right
/// cross-line selection, Ctrl+A select-all, Copy, and Backspace deletion.
#[gpui_kit::test]
fn rendered_shift_arrows_and_select_all_select_across_lines(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Start at the end of "First paragraph" (unit 2) and press Shift+Up twice
    // to select across the blank line into "# Alpha".
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
    });
    press(cx, handle, "shift-up");
    press(cx, handle, "shift-up");
    cx.read(|cx| {
        let sel = rendered.read(cx).doc_selection_range().unwrap();
        assert_eq!(sel, 7.."# Alpha\n\nFirst paragraph".len());
    });

    // Backspace deletes the entire cross-line selection and updates the doc.
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert!(!rendered.read(cx).has_doc_selection());
        assert_eq!(rendered.read(cx).text(), "# Alpha\n\n- one\n- two");
    });

    // Ctrl/Cmd+A selects the entire document, and Backspace clears it.
    press(cx, handle, "secondary-a");
    cx.read(|cx| {
        let sel = rendered.read(cx).doc_selection_range().unwrap();
        assert_eq!(sel, 0.."# Alpha\n\n- one\n- two".len());
    });
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "");
    });
}

/// Pressing Enter after a closing code fence (or Down on the closing fence at
/// the end of the document) exits the code block onto a new line below.
#[gpui_kit::test]
fn rendered_can_exit_fenced_code_block_with_enter_or_down(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend
        .texts
        .borrow_mut()
        .insert(ALPHA, "```rust\nfn main() {}\n```".into());
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // 1. Enter after closing fence (unit 2) releases the code block onto a new line.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input("\n", cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
        assert_eq!(rendered.read(cx).units().len(), 4);
    });

    // 2. Backspace merges back onto the closing fence, then pressing Down at
    // document end creates a new line below and exits the code block.
    press(cx, handle, "backspace");
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
        assert_eq!(rendered.read(cx).units().len(), 4);
    });
}

/// A fenced code block stays compact when inactive, reveals both opening and
/// closing fences when the cursor enters any line inside it, places the caret
/// accurately on click, and keeps zero layout shift while navigating within it.
#[gpui_kit::test]
fn rendered_code_block_click_has_zero_text_shift(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{MouseButton, point, px};
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "```rust\nfn main() {}\nlet x = 1;\n```\nAfter code".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    let (open_before, close_before, code1_before, code1_after, fences_revealed) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Inactive: fences are hidden as compact caps.
            assert!(
                window
                    .try_find(ElementId::NamedInteger(
                        "rendered-code-fence-open".into(),
                        0
                    ))
                    .is_none()
            );
            assert!(
                window
                    .try_find(ElementId::NamedInteger(
                        "rendered-code-fence-close".into(),
                        3
                    ))
                    .is_none()
            );
            let open_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
                .expect("opening fence cap should be rendered")
                .bounds();
            let code1_before = window
                .try_find(ElementId::NamedInteger("rendered-code-line".into(), 1))
                .expect("first code line should be rendered")
                .bounds();
            let close_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .expect("closing fence cap should be rendered")
                .bounds();

            // Click inside line 1: both fences appear and caret lands near click X.
            let click_pt = point(code1_before.origin.x + px(24.), code1_before.center().y);
            window.pointer_down(click_pt, MouseButton::Left, cx);
            window.pointer_up(click_pt, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let open_revealed = window
                .try_find(ElementId::NamedInteger(
                    "rendered-code-fence-open".into(),
                    0,
                ))
                .is_some();
            let close_revealed = window
                .try_find(ElementId::NamedInteger(
                    "rendered-code-fence-close".into(),
                    3,
                ))
                .is_some();
            let line1_len = "fn main() {}".len();
            let code1_after = rendered
                .read(cx)
                .input()
                .read(cx)
                .range_to_bounds(&(0..line1_len))
                .expect("active code line bounds should be laid out");
            (
                open_before,
                close_before,
                code1_before,
                code1_after,
                open_revealed && close_revealed,
            )
        })
        .unwrap();
    cx.run_until_parked();
    let caret_after_click = cx.read(|cx| rendered.read(cx).input().read(cx).cursor());

    // Measure line 2 and the following paragraph while inside the code block,
    // then click line 2 and verify zero X/Y shift.
    let (code2_before_nav, code2_after_nav, after_before_nav, after_after_nav) = cx
        .update_window(handle, |_, window, cx| {
            let code2_before_nav = window
                .try_find(ElementId::NamedInteger("rendered-code-line".into(), 2))
                .expect("second code line should be rendered")
                .bounds();
            let after_before_nav = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .expect("paragraph after code block should be rendered")
                .bounds();
            let click2 = point(
                code2_before_nav.origin.x + px(24.),
                code2_before_nav.center().y,
            );
            window.pointer_down(click2, MouseButton::Left, cx);
            window.pointer_up(click2, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let line2_len = "let x = 1;".len();
            let code2_after_nav = rendered
                .read(cx)
                .input()
                .read(cx)
                .range_to_bounds(&(0..line2_len))
                .expect("second active code line bounds should be laid out");
            let after_after_nav = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .expect("paragraph after code block should still be rendered")
                .bounds();
            (
                code2_before_nav,
                code2_after_nav,
                after_before_nav,
                after_after_nav,
            )
        })
        .unwrap();
    let total_two_line_height = f32::from(close_before.bottom()) - f32::from(open_before.top());
    assert!(
        total_two_line_height <= 80.0,
        "two-line code block should stay compact when inactive, got {total_two_line_height}px"
    );
    assert!(
        fences_revealed,
        "entering a code block must reveal both opening and closing fences"
    );
    assert!(
        caret_after_click > 0 && caret_after_click < "fn main() {}".len(),
        "click inside code line should place caret near click X, got {caret_after_click}"
    );
    let dx1 = (f32::from(code1_after.origin.x) - f32::from(code1_before.origin.x)).abs();
    assert!(
        dx1 <= 1.0,
        "code text X shifted by {dx1}px on enter: before={:?}, after={:?}",
        code1_before.origin,
        code1_after.origin
    );
    let dx2 = (f32::from(code2_after_nav.origin.x) - f32::from(code2_before_nav.origin.x)).abs();
    let dy2 = (f32::from(code2_after_nav.origin.y) - f32::from(code2_before_nav.origin.y)).abs();
    let following_dy =
        (f32::from(after_after_nav.origin.y) - f32::from(after_before_nav.origin.y)).abs();
    assert!(
        dx2 <= 1.0 && dy2 <= 1.0 && following_dy <= 1.0,
        "navigating within code block shifted layout (dx={dx2}px, dy={dy2}px, following_dy={following_dy}px)"
    );
}

/// Long documents in Rendered editing and View mode must scroll vertically on
/// wheel events.
#[gpui_kit::test]
fn rendered_editor_scrolls_long_documents(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point, px};
    init(cx);
    let (backend, _) = Memory::new();
    let long_doc = (0..80)
        .map(|i| format!("Paragraph line number {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    backend.texts.borrow_mut().insert(ALPHA, long_doc);
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    let (before_y, after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            window.scroll(
                "rendered-editor",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        after_y < before_y,
        "rendered editor did not scroll on wheel event: before={before_y:?}, after={after_y:?}"
    );

    // Switch to View (Preview) mode and verify scrolling still works.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(super::layout::Mode::Preview, window, cx);
    });
    let (view_before_y, view_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            window.scroll(
                "rendered-editor",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        view_after_y < view_before_y,
        "view mode did not scroll on wheel event: before={view_before_y:?}, after={view_after_y:?}"
    );

    // Moving the caret to an off-screen line near the bottom scrolls the
    // viewport automatically to keep the caret visible.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(super::layout::Mode::Rendered, window, cx);
    });
    let (caret_before_y, caret_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            let last_unit = rendered.read(cx).units().len().saturating_sub(1);
            rendered.update(cx, |r, cx| r.edit_unit(last_unit, true, window, cx));
            window.render_frame(cx);
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        caret_after_y < caret_before_y - px(200.),
        "moving caret to bottom line did not scroll viewport: before={caret_before_y:?}, after={caret_after_y:?}"
    );
}

/// Tables in Rendered editing open individual cells inline (without expanding
/// to raw pipe Markdown), support Tab/Shift+Tab/Enter/Up/Down navigation with
/// auto-row append, and sync edits back to GFM Markdown.
#[gpui_kit::test]
fn rendered_table_inline_cell_editing_and_navigation(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend
        .texts
        .borrow_mut()
        .insert(ALPHA, "| A | B |\n| --- | --- |\n| 1 | 2 |".into());
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Click cell (1, 0) ("1") and edit it inline; the table must not shift vertically.
    let (cell_before_y, cell_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let cell = ElementId::NamedInteger("rendered-table-cell".into(), 1 << 8);
            let before_y = window.find(cell.clone()).bounds().origin.y;
            window.click(cell.clone(), cx);
            window.render_frame(cx);
            let after_y = window.find(cell).bounds().origin.y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        (f32::from(cell_after_y) - f32::from(cell_before_y)).abs() <= 1.0,
        "focusing table shifted cell vertically: before={cell_before_y:?}, after={cell_after_y:?}"
    );
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((1, 0)));
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "1");
    });

    // Type into cell (1, 0) -> updates GFM table in place.
    cx.update_window(handle, |_, window, cx| {
        window.input("0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| --- | --- |\n| 10 | 2 |"
        );
    });

    // Tab moves to (1, 1); Tab again at the last cell appends a new row at (2, 0).
    press(cx, handle, "tab");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((1, 1))));
    press(cx, handle, "tab");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((2, 0)));
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| --- | --- |\n| 10 | 2 |\n|  |  |"
        );
    });

    // Type in new row, Shift+Tab back, Up to header, and align column right.
    cx.update_window(handle, |_, window, cx| {
        window.input("3", cx);
        window.render_frame(cx);
    })
    .unwrap();
    press(cx, handle, "up");
    press(cx, handle, "up");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 0))));
    // Right at the end of header cell (0, 0) moves to (0, 1) at offset 0;
    // Left at offset 0 moves back to (0, 0).
    press(cx, handle, "right");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 1)));
        assert_eq!(rendered.read(cx).input().read(cx).cursor(), 0);
    });
    press(cx, handle, "left");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 0))));
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.table_set_align(
                0,
                0,
                super::rendered_markdown::TableAlign::Right,
                window,
                cx,
            )
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| ---: | --- |\n| 10 | 2 |\n| 3 |  |"
        );
    });

    // Open column 0 Grab menu and move column 0 to the right (swaps A and B).
    cx.update_window(handle, |_, window, cx| {
        window.click(ElementId::NamedInteger("table-col-grab".into(), 0), cx);
        window.render_frame(cx);
        window.click(
            ElementId::NamedInteger("table-menu-move-col-right".into(), 0),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| B | A |\n| --- | ---: |\n| 2 | 10 |\n|  | 3 |"
        );
    });

    // Open body row 1 Grab menu and move row 1 down (swaps rows 1 and 2).
    cx.update_window(handle, |_, window, cx| {
        window.click(ElementId::NamedInteger("table-row-grab".into(), 1), cx);
        window.render_frame(cx);
        window.click(
            ElementId::NamedInteger("table-menu-move-row-down".into(), 0),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| B | A |\n| --- | ---: |\n|  | 3 |\n| 2 | 10 |"
        );
    });
}

/// Callouts (including fold toggle), `$$ ... $$` math blocks, and footnote
/// definitions render cleanly in Rendered editing.
#[gpui_kit::test]
fn rendered_callouts_math_blocks_and_footnotes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "> [!tip]- Hint\n> Hidden body\n\n$$\nE = mc^2\n$$\n\n[^1]: Note text".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let callout = ElementId::NamedInteger("rendered-callout".into(), 0);
        let collapsed_h = window.find(callout.clone()).bounds().size.height;
        window.click(ElementId::NamedInteger("callout-fold".into(), 0), cx);
        window.render_frame(cx);
        let expanded_h = window.find(callout).bounds().size.height;
        assert!(
            expanded_h > collapsed_h,
            "expanding callout should grow height: collapsed={collapsed_h:?}, expanded={expanded_h:?}"
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-math-block".into(), 2))
                .is_some()
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-footnote-def".into(), 4))
                .is_some()
        );
    })
    .unwrap();
}

/// Note embeds (`![[Beta]]`) and external images with width (`![alt|240](url)`)
/// render cleanly in Rendered editing.
#[gpui_kit::test]
fn rendered_embeds_and_external_images(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend
        .texts
        .borrow_mut()
        .insert(BETA, "# Beta\n\nEmbedded paragraph".into());
    backend.texts.borrow_mut().insert(
        ALPHA,
        "![[Beta]]\n\n![sample|240](https://example.com/pic.png)".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-embed".into(), 0))
                .is_some()
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-image".into(), 2))
                .is_some()
        );
    })
    .unwrap();
}

/// Headings and parent list items fold and unfold their child sections in
/// Rendered editing and View mode.
#[gpui_kit::test]
fn rendered_folds_headings_and_nested_lists(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "# Section 1\nBody under 1\n# Section 2\n- parent\n  - child".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Unit 1 ("Body under 1") is visible before folding Section 1 (unit 0).
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
                .is_some()
        );
        window.click(
            ElementId::NamedInteger("rendered-fold-toggle".into(), 0),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
                .is_none(),
            "folding heading must hide child paragraph"
        );
        // Unit 2 ("# Section 2") remains visible.
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 2))
                .is_some()
        );
        // Fold parent list item (unit 3) -> hides nested child (unit 4).
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .is_some()
        );
        window.click(
            ElementId::NamedInteger("rendered-fold-toggle".into(), 3),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .is_none(),
            "folding parent list item must hide nested child"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn inline_tag_pills_render_and_click_into_tag_search(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "- タグ：#Tutorial #markdown/guide\n\n#aiueo".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    let list_id = ElementId::NamedInteger("rendered-inline".into(), 0);
    let tutorial_offset = "タグ：".len() as u64;
    let tutorial_pill = ElementId::NamedInteger(format!("{list_id}-tag-0").into(), tutorial_offset);

    let para_id = ElementId::NamedInteger("rendered-inline".into(), 2);
    let aiueo_pill = ElementId::NamedInteger(format!("{para_id}-tag-0").into(), 0);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(tutorial_pill.clone()).visible());
        assert!(window.find(aiueo_pill.clone()).visible());
        window.click(tutorial_pill, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.shell.left, super::shell::LeftView::Search);
        assert_eq!(wb.search.read(cx).value().as_ref(), "#Tutorial");
        assert!(
            rendered.read(cx).active_range().is_none(),
            "clicking inline tag pill must not enter edit mode"
        );
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(aiueo_pill, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.search.read(cx).value().as_ref(), "#aiueo");
    });
}

#[gpui_kit::test]
fn in_document_find_and_replace_steps_replaces_and_undoes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "Alpha first\n\nbeta ALPHA second\n\nalpha third".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Open Find via command and search case-insensitively.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(super::commands::Command::FindInDocument, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.set_find_query("alpha", window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert!(rendered.read(cx).is_find_open());
        assert_eq!(rendered.read(cx).find_status(), Some((1, 3)));
    });

    // Toggle case sensitivity -> only lowercase "alpha" matches.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.toggle_find_case(cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).find_status(), Some((1, 1)));
    });

    // Turn case sensitivity back off: stays anchored at `"alpha third"` (3/3);
    // stepping twice wraps to 1/3 then lands on `"ALPHA second"` (2/3).
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.toggle_find_case(cx);
            assert_eq!(r.find_status(), Some((3, 3)));
            r.find_step(true, window, cx);
            assert_eq!(r.find_status(), Some((1, 3)));
            r.find_step(true, window, cx);
            r.toggle_find_replace(window, cx);
            r.set_find_replacement("Omega", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).find_status(), Some((2, 3)));
    });

    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.replace_current_match(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta Omega second\n\nalpha third"
        );
        assert_eq!(rendered.read(cx).find_status(), Some((2, 2)));
    });

    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert_eq!(r.replace_all_matches(window, cx), 2);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Omega first\n\nbeta Omega second\n\nOmega third"
        );
        assert_eq!(rendered.read(cx).find_status(), Some((0, 0)));
    });

    // One undo reverts Replace All cleanly, second undo reverts Replace One.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta Omega second\n\nalpha third"
        );
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
            r.close_find(window, cx);
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta ALPHA second\n\nalpha third"
        );
        assert!(!rendered.read(cx).is_find_open());
    });
}

#[gpui_kit::test]
fn undo_covers_cross_line_selection_replace_and_multiline_footnotes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "Body[^1]\n\n[^1]: First line\n  Second line".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Multi-line footnote definition stays grouped and returns both lines for preview.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-footnote-back".into(), 2))
                .is_some()
        );
    })
    .unwrap();

    // Select all across lines, replace, then undo back to the original document.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.select_all(window, cx);
            assert!(r.replace_doc_selection("Cleared", false, window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "Cleared");
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Body[^1]\n\n[^1]: First line\n  Second line"
        );
    });
}

#[test]
fn inline_tag_and_plugin_completion_triggers_respect_boundaries() {
    use super::doclinks::{typed_plugin_trigger, typed_tag_open};

    // Heading `#` at line start or `##` must NOT open the tag picker.
    assert!(!typed_tag_open("#", 1..1));
    assert!(!typed_tag_open("line\n#", 6..6));
    assert!(!typed_tag_open("##", 2..2));
    assert!(!typed_tag_open("https://example.com/#", 21..21));

    // Inline `#` after whitespace or Japanese punctuation MUST open it.
    assert!(typed_tag_open("See #", 5..5));
    let jp = "タグ：#";
    assert!(typed_tag_open(jp, jp.len()..jp.len()));

    // Plugin custom prefix trigger fires on exact prefix, not repeated chars.
    assert!(typed_plugin_trigger("note :", 6..6, ":"));
    assert!(!typed_plugin_trigger("note ::", 7..7, ":"));
    assert!(!typed_plugin_trigger("word", 4..4, "word"));
}

#[gpui_kit::test]
fn code_block_copy_button_copies_body_without_entering_edit_mode(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "Intro\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    let block_start = "Intro\n\n".len() as u64;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let fence_open_bounds = window
            .find(ElementId::NamedInteger("rendered-block".into(), 2))
            .bounds();
        assert!(
            fence_open_bounds.size.height <= gpui_kit::px(12.),
            "inactive code fence cap must stay compact without button inflation, got {:?}",
            fence_open_bounds.size.height
        );
        window.click(
            ElementId::NamedInteger("code-block-copy".into(), block_start),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("fn main() {\n    println!(\"hi\");\n}")
        );
        assert!(
            rendered.read(cx).active_range().is_none(),
            "clicking copy button should not switch code fence into edit mode"
        );
    });
}

#[gpui_kit::test]
fn shift_click_drag_and_preview_selection_work_accurately(cx: &mut TestAppContext) {
    use gpui_kit::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point, px,
    };

    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "First line here\nSecond line here\n```rust\nlet x = 1;\n```".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(super::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Place caret at byte 6 ("First |line here") on unit 0.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| {
            r.edit_unit(0, false, window, cx);
            r.input().update(cx, |input, cx| {
                input.set_selected_range(6..6, cx);
            });
        });
    });

    // Shift+Click on unit 1 ("Second line here") extends selection from byte 6
    // into line 2 without highlighting from column 0 of line 1.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let u1 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 1))
            .bounds();
        let target = point(u1.origin.x + px(40.), u1.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let first_sel = cx.read(|cx| rendered.read(cx).doc_selection_range());
    let first_sel = first_sel.expect("Shift+Click should create a doc_selection");
    assert_eq!(
        first_sel.start, 6,
        "anchor must stay at exact caret offset 6"
    );
    assert!(
        first_sel.end > "First line here\n".len(),
        "selection head must land inside line 2 (got {first_sel:?})"
    );

    // Shift+Click again onto the code line (unit 3) keeps the same anchor 6.
    cx.update_window(handle, |_, window, cx| {
        let u3 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 3))
            .bounds();
        let target = point(u3.origin.x + px(60.), u3.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let sel = rendered
            .read(cx)
            .doc_selection_range()
            .expect("Shift+Click on code block should extend selection");
        assert_eq!(sel.start, 6);
        assert!(sel.end > "First line here\nSecond line here\n```rust\n".len());
    });

    // Dragging from an active Textarea vertically into the next line promotes
    // seamlessly into doc_selection.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let active_bounds = window.find("rendered-source").bounds();
        let u1 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 1))
            .bounds();
        let start = point(active_bounds.origin.x + px(24.), active_bounds.center().y);
        let end = point(u1.origin.x + px(48.), u1.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: start,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(MouseMoveEvent {
                position: end,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: end,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let sel = rendered
            .read(cx)
            .doc_selection_range()
            .expect("dragging out of active line should promote to doc_selection");
        assert!(sel.start < "First line here".len());
        assert!(sel.end > "First line here\n".len());
    });

    // Paste replaces an active doc_selection cleanly.
    cx.update(|cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("REPLACED".to_owned()));
    });
    press(cx, handle, "secondary-v");
    cx.read(|cx| {
        assert!(rendered.read(cx).text().contains("REPLACED"));
        assert!(!rendered.read(cx).has_doc_selection());
    });

    // Preview (read-only) mode supports Select All, Copy, and Escape.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(super::layout::Mode::Preview, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::Focusable as _;
        let focus = rendered.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
    })
    .unwrap();
    press(cx, handle, "secondary-a");
    cx.read(|cx| {
        assert!(rendered.read(cx).has_doc_selection());
    });
    press(cx, handle, "secondary-c");
    cx.read(|cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some(rendered.read(cx).text())
        );
    });
    press(cx, handle, "escape");
    cx.read(|cx| {
        assert!(!rendered.read(cx).has_doc_selection());
    });
}
