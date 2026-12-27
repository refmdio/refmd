//! Headless tests of the tags and backlinks sheet.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};

use super::{DetailsEvent, DocumentDetails, References, markdown_link, normalize_tag};
use crate::shared::{DocumentItem, ItemId, Reply};
use crate::testing::{TestBackend, delegate_backend};

const WORKSPACE: ItemId = ItemId([1; 16]);
const PLAN: ItemId = ItemId([2; 16]);
const NOTES: ItemId = ItemId([3; 16]);

struct Fake {
    inner: Rc<TestBackend>,
    tags: RefCell<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self::with_body("")
    }
}

impl Fake {
    fn with_body(body: &str) -> Self {
        let inner = TestBackend::new();
        let body_cell = Rc::new(RefCell::new(body.to_owned()));
        let reader = body_cell.clone();
        inner.on_document_text(move |_, _| ready(Ok(reader.borrow().clone())));
        Self {
            inner,
            tags: RefCell::default(),
        }
    }
}

fn ready<T: 'static>(result: Result<T, String>) -> Reply<T> {
    Box::pin(futures::future::ready(result))
}

delegate_backend!(Fake, inner);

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
    let backend = Rc::new(Fake::with_body(
        "---\ntags:\n  - Q3\n---\nタグ：#tutorial #Work/Plan\n",
    ));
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

#[gpui_kit::test]
fn out_of_order_failed_tag_save_does_not_clobber_newer_succeeded_save(cx: &mut TestAppContext) {
    use std::collections::VecDeque;

    use futures::channel::oneshot;

    type PendingTagSave = (Vec<String>, oneshot::Sender<Result<(), String>>);

    struct ControlledTags {
        inner: Rc<TestBackend>,
        pending: RefCell<VecDeque<PendingTagSave>>,
    }

    delegate_backend!(ControlledTags, inner);

    impl References for ControlledTags {
        fn document_tags(&self, _: ItemId, _: ItemId) -> Reply<Vec<String>> {
            ready(Ok(Vec::new()))
        }
        fn set_document_tags(&self, _: ItemId, _: ItemId, tags: Vec<String>) -> Reply<()> {
            let (tx, rx) = oneshot::channel();
            self.pending.borrow_mut().push_back((tags, tx));
            Box::pin(async move { rx.await.unwrap_or_else(|_| Err("dropped".into())) })
        }
        fn workspace_tags(&self, _: ItemId) -> Reply<Vec<String>> {
            ready(Ok(Vec::new()))
        }
        fn backlinks(&self, _: ItemId, _: ItemId) -> Reply<Vec<DocumentItem>> {
            ready(Ok(Vec::new()))
        }
    }

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let backend = Rc::new(ControlledTags {
        inner: TestBackend::new(),
        pending: RefCell::default(),
    });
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
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        details.update(cx, |d, cx| {
            d.add("alpha".into(), window, cx);
            d.add("beta".into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let (first_tags, first_tx) = backend
        .pending
        .borrow_mut()
        .pop_front()
        .expect("first save");
    let (second_tags, second_tx) = backend
        .pending
        .borrow_mut()
        .pop_front()
        .expect("second save");
    assert_eq!(first_tags, vec!["alpha"]);
    assert_eq!(second_tags, vec!["alpha", "beta"]);

    // Newer save succeeds first; older save fails later.
    second_tx.send(Ok(())).unwrap();
    cx.run_until_parked();
    first_tx.send(Err("stale network error".into())).unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| details.read(cx).tags().to_vec()),
        vec!["alpha".to_owned(), "beta".to_owned()],
        "older failed save must not roll back newer succeeded tags"
    );
}
