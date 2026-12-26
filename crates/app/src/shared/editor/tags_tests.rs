//! Headless tests of the tags and backlinks sheet.

use std::cell::RefCell;
use std::rc::Rc;

use futures::stream::LocalBoxStream;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::{DetailsEvent, DocumentDetails, References, markdown_link, normalize_tag};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, WorkspaceItem,
};

const WORKSPACE: ItemId = ItemId([1; 16]);
const PLAN: ItemId = ItemId([2; 16]);
const NOTES: ItemId = ItemId([3; 16]);

#[derive(Default)]
struct Fake {
    tags: RefCell<Vec<String>>,
    body: RefCell<String>,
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
        ready(Ok(self.body.borrow().clone()))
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

impl References for Fake {
    fn document_tags(&self, _: ItemId, _: ItemId) -> Reply<Vec<String>> {
        ready(Ok(self.tags.borrow().clone()))
    }
    fn set_document_tags(&self, _: ItemId, _: ItemId, tags: Vec<String>) -> Reply<()> {
        *self.tags.borrow_mut() = tags;
        ready(Ok(()))
    }
    fn workspace_tags(&self, _: ItemId) -> Reply<Vec<String>> {
        ready(Ok(vec!["roadmap".into(), "q3".into()]))
    }
    fn backlinks(&self, _: ItemId, _: ItemId) -> Reply<Vec<DocumentItem>> {
        ready(Ok(vec![DocumentItem {
            resource: NOTES,
            title: "Notes".into(),
            kind: "markdown".into(),
            parent: None,
            trashed: None,
        }]))
    }
}

#[test]
fn tags_and_links_are_written_as_the_engine_reads_them() {
    assert_eq!(normalize_tag(" #Q3 ").as_deref(), Some("Q3"));
    assert_eq!(normalize_tag("a b"), None);
    assert_eq!(normalize_tag("2026"), None);
    let link = markdown_link("Plan [draft]", WORKSPACE, PLAN);
    assert!(link.starts_with("[Plan draft](refmd://items/"), "{link}");
}

#[gpui_kit::test]
fn adds_and_removes_tags_and_opens_linking_documents(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let backend = Rc::new(Fake::default());
    let (handle, details) = {
        let backend = backend.clone();
        crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(500.), px(700.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    DocumentDetails::new(backend, WORKSPACE, PLAN, "Plan".into(), window, cx)
                })
            },
        )
        .expect("open test window")
    };
    let opened = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let opened = opened.clone();
        cx.subscribe(&details, move |_, event, _| {
            let DetailsEvent::Open(resource) = event;
            opened.borrow_mut().push(*resource);
        })
        .detach();
    });
    cx.run_until_parked();

    // A typed tag is added; a suggestion is added with one click.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("tag-input", cx);
        window.input("#Ideas", cx);
        window.click("add-tag", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*backend.tags.borrow(), ["Ideas"]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("suggest-roadmap", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*backend.tags.borrow(), ["Ideas", "roadmap"]);

    // Invalid text is refused with a reason; a tag is removed.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("tag-input", cx);
        window.input("a b", cx);
        window.click("add-tag", cx);
        window.render_frame(cx);
        assert!(window.find("details-message").visible());
        window.click("remove-tag-Ideas", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*backend.tags.borrow(), ["roadmap"]);

    // A document that links here opens.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(
            SharedString::from(format!("backlink-{}", NOTES.encode())),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*opened.borrow(), [NOTES]);
    assert_eq!(cx.read(|cx| details.read(cx).tags().to_vec()), ["roadmap"]);
}

#[gpui_kit::test]
fn displays_and_activates_inline_and_frontmatter_tags(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let backend = Rc::new(Fake {
        tags: RefCell::new(Vec::new()),
        body: RefCell::new("---\ntags:\n  - Q3\n---\nタグ：#tutorial #Work/Plan\n".to_owned()),
    });
    let clicked = Rc::new(RefCell::new(Vec::new()));
    let (handle, details) = {
        let backend = backend.clone();
        let clicked = clicked.clone();
        crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(500.), px(700.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                crate::shared::links::on_tag_click(window, cx, move |tag, _, _| {
                    clicked.borrow_mut().push(tag.to_owned());
                });
                cx.new(|cx| {
                    DocumentDetails::new(backend, WORKSPACE, PLAN, "Plan".into(), window, cx)
                })
            },
        )
        .expect("open test window")
    };
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| details.read(cx).body_tags().to_vec()),
        ["Q3", "tutorial", "work/plan"]
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("inline-tag-tutorial").visible());
        assert!(window.find("inline-tag-work/plan").visible());
        // `q3` from workspace suggestions is excluded because frontmatter has `Q3`.
        assert!(window.try_find("suggest-q3").is_none());
        window.click("inline-tag-tutorial", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(*clicked.borrow(), ["tutorial"]);
}
