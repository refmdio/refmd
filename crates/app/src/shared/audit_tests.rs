//! Headless tests of the audit log panel.

use std::cell::RefCell;
use std::rc::Rc;

use futures::stream::LocalBoxStream;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::{Audit, AuditKind, AuditLog, AuditPanel, AuditRow, actor, describe};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, WorkspaceItem,
};

struct Fake {
    log: RefCell<Result<AuditLog, String>>,
}

fn ready<T: 'static>(result: Result<T, String>) -> Reply<T> {
    Box::pin(futures::future::ready(result))
}

impl Backend for Fake {
    fn label(&self) -> SharedString {
        "refmd.example".into()
    }
    fn features(&self) -> Features {
        Features::default()
    }
    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
        ready(Ok(Vec::new()))
    }
    fn documents(&self, _: ItemId) -> Reply<Vec<DocumentItem>> {
        ready(Ok(Vec::new()))
    }
    fn document_text(&self, _: ItemId, _: ItemId) -> Reply<String> {
        ready(Ok(String::new()))
    }
    fn search(&self, _: String) -> Reply<Vec<SearchItem>> {
        ready(Ok(Vec::new()))
    }
    fn create_workspace(&self, _: String) -> Reply<ItemId> {
        ready(Err("unused".into()))
    }
    fn create_document(&self, _: ItemId, _: String, _: String, _: Option<ItemId>) -> Reply<ItemId> {
        ready(Err("unused".into()))
    }
    fn set_text(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
        ready(Ok(()))
    }
    fn rename(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
        ready(Ok(()))
    }
    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        None
    }
}

impl Audit for Fake {
    fn audit_log(&self, _: ItemId) -> Reply<AuditLog> {
        let log = self.log.borrow().clone();
        // Answered later, as by the web client's worker.
        Box::pin(async move {
            futures::future::ready(()).await;
            log
        })
    }
}

fn row(at: u64, action: AuditKind, resource: Option<ItemId>, title: Option<&str>) -> AuditRow {
    AuditRow {
        at,
        action,
        actor: Some(ItemId([1; 16]).encode()),
        actor_name: Some("alice@example.com".into()),
        subject: None,
        subject_name: None,
        role_name: None,
        resource: resource.map(|resource| resource.encode()),
        title: title.map(str::to_owned),
        verified: resource.is_none(),
        permitted: true,
    }
}

fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(600.), px(700.)),
        ))),
        ..Default::default()
    }
}

#[test]
fn items_read_as_sentences_naming_who_and_what() {
    let plan = ItemId([7; 16]);
    let mut added = row(3, AuditKind::AddedMember, None, None);
    added.subject_name = Some("bob@example.com".into());
    added.role_name = Some("Editor".into());
    assert_eq!(describe(&added), "Added bob@example.com as Editor");
    assert_eq!(
        describe(&row(4, AuditKind::Trashed, Some(plan), Some("Plan"))),
        "Moved “Plan” to the trash"
    );
    // A purged resource whose title this device never knew.
    assert_eq!(
        describe(&row(5, AuditKind::Purged, Some(plan), None)),
        "Deleted “a deleted document” permanently"
    );
    let mut guest = row(6, AuditKind::Created, Some(plan), Some(""));
    guest.actor = None;
    assert_eq!(actor(&guest), "A guest");
    assert_eq!(describe(&guest), "Created “Untitled”");
}

#[gpui_kit::test]
fn filters_by_document_and_shows_failures(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (plan, notes) = (ItemId([7; 16]), ItemId([8; 16]));
    let mut purge = row(5, AuditKind::Purged, Some(plan), Some("Plan"));
    purge.permitted = false;
    let backend = Rc::new(Fake {
        log: RefCell::new(Ok(AuditLog {
            permitted: true,
            rows: vec![
                purge,
                row(4, AuditKind::Created, Some(notes), Some("Notes")),
                row(3, AuditKind::Created, Some(plan), Some("Plan")),
                row(1, AuditKind::CreatedWorkspace, None, None),
            ],
            unreadable: 2,
        })),
    });
    let workspace = ItemId([9; 16]);
    let (handle, panel) = cx.update(|cx| {
        let backend = backend.clone();
        gpui_kit::open_window(window_options(), cx, |window, cx| {
            cx.new(|cx| AuditPanel::new(backend, workspace, window, cx))
        })
        .expect("open test window")
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("audit-filter").visible());
        assert_eq!(panel.read(cx).rows().len(), 4);
        panel.update(cx, |panel, cx| panel.set_filter(Some(plan), window, cx));
        let shown: Vec<AuditKind> = panel.read(cx).rows().iter().map(|row| row.action).collect();
        assert_eq!(shown, vec![AuditKind::Purged, AuditKind::Created]);
        assert!(!panel.read(cx).rows()[0].permitted);
        window.render_frame(cx);
    })
    .unwrap();

    // Without view_audit, the panel says who can see the log.
    *backend.log.borrow_mut() = Ok(AuditLog::default());
    cx.update_window(handle, |_, window, cx| {
        panel.update(cx, |panel, cx| panel.refresh(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("audit-forbidden").visible());
        assert!(window.try_find("audit-filter").is_none());
    })
    .unwrap();

    // A failure is shown in place of the log.
    *backend.log.borrow_mut() = Err("The engine answered unexpectedly.".into());
    cx.update_window(handle, |_, window, cx| {
        panel.update(cx, |panel, cx| panel.refresh(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("audit-error").visible());
        assert!(panel.read(cx).rows().is_empty());
        assert!(window.try_find("audit-filter").is_none());
    })
    .unwrap();
}
