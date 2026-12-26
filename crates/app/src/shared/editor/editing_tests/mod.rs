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

use crate::shared::commands::{Command, parse};
use crate::shared::layout::{Axis, Mode};
use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{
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
