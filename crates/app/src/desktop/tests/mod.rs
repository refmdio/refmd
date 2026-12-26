//! Headless UI tests of the desktop client.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions, px, size,
};
use refmd_engine::keystore::MemoryKeyStorage;
use refmd_engine::session::{Paths, SessionOptions, auth};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Changes, Engine};

use super::backend::Backend;

/// Initializes GPUI Kit with reduced motion, so that sheets and dialogs are
/// in place in the first frame.
pub(super) fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::shared::code_colors::keep(cx);
        cx.set_reduce_motion(true);
    });
}

pub(super) fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1100.), px(760.)),
        ))),
        ..Default::default()
    }
}

mod accessibility_tests;
mod attachments_and_preview;
mod auth_and_enrollment;
mod comments;
mod conformance_tests;
mod documents_and_tree;
mod fork_tests;
mod offline_tests;
mod plugins;
mod sharing_tests;
mod ui_and_tabs;
mod workspace_and_members;

/// An account whose engine synchronizes with a server held in memory after
/// every local change.
pub(crate) fn local_backend() -> (Rc<Backend>, Arc<Mutex<Engine>>) {
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    let server = Rc::new(RefCell::new(LocalServer::default()));
    server.borrow_mut().sync(&mut engine).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let shared = engine.clone();
    let backend = Backend::local(engine.clone(), "https://refmd.test", move || {
        server
            .borrow_mut()
            .sync(&mut shared.lock().unwrap())
            .unwrap();
    });
    (Rc::new(backend), engine)
}

/// Same as [`local_backend`], backed by on-disk SQLCipher WAL at `db_path` so
/// benchmarks include real disk encryption/decryption and fsync behavior.
pub(crate) fn local_backend_on_disk(
    db_path: &std::path::Path,
) -> (Rc<Backend>, Arc<Mutex<Engine>>) {
    let mut engine =
        Engine::open(Store::open(db_path, &DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    let server = Rc::new(RefCell::new(LocalServer::default()));
    server.borrow_mut().sync(&mut engine).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let shared = engine.clone();
    let backend = Backend::local(engine.clone(), "https://refmd.test", move || {
        server
            .borrow_mut()
            .sync(&mut shared.lock().unwrap())
            .unwrap();
    });
    (Rc::new(backend), engine)
}

pub(super) struct Shared {
    server: Rc<RefCell<LocalServer>>,
}

impl Shared {
    pub(super) fn new() -> Self {
        Self {
            server: Rc::new(RefCell::new(LocalServer::default())),
        }
    }

    pub(super) fn engine(&self) -> Arc<Mutex<Engine>> {
        Arc::new(Mutex::new(
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap(),
        ))
    }

    pub(super) fn sync(&self, engine: &Arc<Mutex<Engine>>) -> Changes {
        self.server
            .borrow_mut()
            .sync(&mut engine.lock().unwrap())
            .unwrap()
    }

    /// A backend that sends local changes to the shared server.
    pub(super) fn backend(&self, engine: &Arc<Mutex<Engine>>) -> Backend {
        let server = self.server.clone();
        let shared = engine.clone();
        Backend::local(engine.clone(), "https://refmd.test", move || {
            server
                .borrow_mut()
                .sync(&mut shared.lock().unwrap())
                .unwrap();
        })
    }
}

/// Teaches one engine another's account log, as an account lookup does.
fn learn(engine: &Arc<Mutex<Engine>>, other: &Arc<Mutex<Engine>>) {
    let other = other.lock().unwrap();
    let account = other.account().unwrap().unwrap();
    let mut engine = engine.lock().unwrap();
    for record in other.account_records(account).unwrap() {
        engine.add_account_record(account, &record).unwrap();
    }
}

pub(super) fn member_of(
    engine: &Arc<Mutex<Engine>>,
    workspace: refmd_engine::Id,
    account: refmd_engine::Id,
) -> bool {
    engine
        .lock()
        .unwrap()
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .members
        .contains_key(&account)
}

/// Clicks the item `label` of the menu a button opens.
fn choose_from_menu(
    window: &mut gpui_kit::Window,
    trigger: gpui_kit::ElementId,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    window.render_frame(cx);
    window.click(trigger, cx);
    window.render_frame(cx);
    let item = window
        .find_all_by_label(label)
        .into_iter()
        .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
        .expect("the menu item")
        .bounds()
        .center();
    window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
    window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
}

/// Lets `new` ask to join the account and `full` answer, as their sessions
/// do, and returns the emoji the new device shows and the prompts `full`'s
/// session reports, as the workbench receives them.
fn ask_to_join(
    shared: &Shared,
    full: &Arc<Mutex<refmd_engine::Engine>>,
    new: &Arc<Mutex<refmd_engine::Engine>>,
) -> ([u8; 7], crate::shared::model::BackendEvent) {
    use refmd_engine::Enrolling;
    use refmd_engine::session::SessionEvent;
    // The server stores the request now, as the prompt's time limit counts
    // from then.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    shared.server.borrow_mut().set_clock(now);
    new.lock()
        .unwrap()
        .request_enrollment("Laptop", now)
        .unwrap();
    shared.sync(new);
    shared.sync(full);
    full.lock().unwrap().answer_enrollment_requests(1).unwrap();
    shared.sync(full);
    shared.sync(new);
    let Enrolling::Compare { emoji } = new.lock().unwrap().enrollment_progress(1).unwrap() else {
        panic!("the new device shows the emoji");
    };
    shared.sync(new);
    shared.sync(full);
    let prompts = full.lock().unwrap().enrollment_prompts(1).unwrap();
    let event = super::backend::shared_backend::translate(SessionEvent::EnrollmentPrompts(prompts))
        .expect("an event");
    (emoji, event)
}
