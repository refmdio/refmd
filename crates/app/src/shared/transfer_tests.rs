//! Headless tests of importing and exporting from the workbench.

use std::cell::RefCell;
use std::rc::Rc;

use futures::stream::LocalBoxStream;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::{ExportReport, ImportReport, Transfer, export_message, import_message};
use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, WorkspaceItem,
};

const WORKSPACE: ItemId = ItemId([1; 16]);

#[derive(Default)]
struct Fake {
    imports: RefCell<Vec<(ItemId, Option<ItemId>)>>,
    exports: RefCell<Vec<(ItemId, Option<ItemId>, String)>>,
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
        ready(Ok(vec![WorkspaceItem {
            workspace: WORKSPACE,
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        }]))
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

impl crate::shared::manage::Manage for Fake {}

impl crate::shared::comments::Comments for Fake {}

impl Hooks for Fake {
    type Extra = ();

    fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}

    fn workspace_pages(
        _: &mut Workbench<Self>,
        _: ItemId,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        vec![super::transfer_page(&cx.entity().downgrade())]
    }
}

impl Transfer for Fake {
    fn import(
        self: Rc<Self>,
        workspace: ItemId,
        parent: Option<ItemId>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::App,
    ) -> Reply<Option<ImportReport>> {
        self.imports.borrow_mut().push((workspace, parent));
        ready(Ok(Some(ImportReport {
            documents: 3,
            folders: 1,
            attachments: 1,
            skipped: vec![("unused.pdf".into(), "not a Markdown file".into())],
            other_files: Vec::new(),
        })))
    }

    fn export(
        self: Rc<Self>,
        workspace: ItemId,
        root: Option<ItemId>,
        name: String,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::App,
    ) -> Reply<Option<ExportReport>> {
        self.exports.borrow_mut().push((workspace, root, name));
        ready(Ok(Some(ExportReport {
            files: 4,
            destination: "/tmp/Team".into(),
            skipped: 0,
            missing_attachments: 0,
        })))
    }
}

#[test]
fn reports_read_as_sentences() {
    let report = ImportReport {
        documents: 1,
        folders: 0,
        attachments: 2,
        skipped: vec![("a.pdf".into(), "not a Markdown file".into())],
        other_files: Vec::new(),
    };
    assert_eq!(
        import_message(&report),
        "Imported 1 document and 2 attachments. \
         Skipped 1 file: not Markdown, or used by no document."
    );
    let export = ExportReport {
        files: 2,
        destination: "/home/me/Team".into(),
        skipped: 0,
        missing_attachments: 1,
    };
    assert_eq!(
        export_message(&export),
        "Exported 2 files to /home/me/Team. \
         Links to 1 attachment were left as they are: they aren't on this device yet."
    );
}

#[gpui_kit::test]
fn imports_into_the_workspace_and_exports_it_after_confirming(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let backend = Rc::new(Fake::default());
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1100.), px(760.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| cx.new(|cx| Workbench::new(backend, window, cx)),
        )
        .expect("open test window")
    };
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench.read(cx).selected_workspace()),
        Some(WORKSPACE)
    );

    // From the workspace's dialog, opened from its menu.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "workspace-menu",
            &crate::i18n::tr("workspace.settings"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("transfer-import", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*backend.imports.borrow(), [(WORKSPACE, None)]);

    // Exporting asks first, naming what is exported.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("transfer-export", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(backend.exports.borrow().is_empty());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        *backend.exports.borrow(),
        [(WORKSPACE, None, "Team".to_owned())]
    );
}

#[test]
fn import_formats_are_matched_by_extension() {
    use crate::shared::plugins::{Processor, ProcessorKind};
    let format = |id: &str, extensions: &[&str]| Processor {
        plugin: "org.example".into(),
        id: id.into(),
        title: id.into(),
        kind: ProcessorKind::Import {
            extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
        },
    };
    let formats = [format("a", &["csv", "tsv"]), format("b", &["csv"])];
    assert_eq!(super::extension_of("Ideas.CSV").as_deref(), Some("csv"));
    assert_eq!(super::extension_of(".csv"), None);
    assert_eq!(super::formats_for(&formats, "csv").len(), 2, "a choice");
    assert_eq!(super::formats_for(&formats, "tsv")[0].id, "a");
    assert!(super::formats_for(&formats, "pdf").is_empty());
}
