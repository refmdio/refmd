//! Headless tests of the shared interface against a backend that answers
//! later, as the web client's engine worker does.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{BackendEvent, DocumentItem, ItemId, Reply, Status, WorkspaceItem};
use crate::testing::{TestBackend, delegate_backend, later};

#[derive(Default)]
struct ExtraState {
    /// The publication the server reports for any document.
    publication: Option<crate::shared::manage::PublicationState>,
    links: crate::shared::manage::Links,
}

struct Fake {
    inner: Rc<TestBackend>,
    extra: RefCell<ExtraState>,
}

impl Fake {
    fn new() -> (Rc<Self>, UnboundedSender<BackendEvent>) {
        let (inner, senders) = TestBackend::with_streams();
        inner.set_async_replies(true);
        let fake = Self {
            inner,
            extra: RefCell::default(),
        };
        (Rc::new(fake), senders.events)
    }
}

delegate_backend!(Fake, inner);

impl crate::shared::comments::Comments for Fake {}

impl Hooks for Fake {
    type Extra = ();

    fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}
}

fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1100.), px(760.)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn works_with_a_backend_that_answers_later(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, events) = Fake::new();
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // A workspace created through the dialog is listed once the backend
    // answers.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("empty-action").visible());
        window.click("empty-action", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("name-input", cx);
        window.input("Team notes", cx);
        window.click("create-named", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let workspace = cx.read(|cx| {
        let workbench = workbench.read(cx);
        assert_eq!(workbench.workspaces().len(), 1);
        workbench.selected_workspace().unwrap()
    });

    // A new document opens with its title focused, and edits are saved after
    // a pause in typing.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("document-title").focused(), Some(true));
        window.input("Plan", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Hello", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let document = cx.read(|cx| workbench.read(cx).editor().unwrap().read(cx).resource());
    {
        assert_eq!(
            backend.inner.texts.borrow()[&(workspace, document)],
            "Hello"
        );
        assert_eq!(
            backend.inner.documents.borrow()[&workspace][0].title,
            "Plan"
        );
    }

    // Changes from others reach the open editor, and the connection's state
    // is shown.
    backend
        .inner
        .texts
        .borrow_mut()
        .insert((workspace, document), "Remote: Hello".to_owned());
    events
        .unbounded_send(BackendEvent::Changed {
            workspaces: vec![workspace],
            documents: vec![(workspace, document)],
            account: false,
        })
        .unwrap();
    events
        .unbounded_send(BackendEvent::Status(Status::Online))
        .unwrap();
    cx.run_until_parked();
    let shown = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .body()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(shown, "Remote: Hello");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("sync-status").label(), Some("Syncing…"));
    })
    .unwrap();
    events.unbounded_send(BackendEvent::CaughtUp).unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("sync-status").label(), Some("Synced"));
    })
    .unwrap();

    // Search finds the document once the backend answers.
    cx.update_window(handle, |_, window, cx| {
        window.click("view-search", cx);
        window.render_frame(cx);
        window.click("search", cx);
        window.input("Remote", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench.read(cx).result_titles()),
        vec!["Plan".to_owned()]
    );
}

#[gpui_kit::test]
fn a_document_being_fetched_shows_that_it_loads(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    backend
        .inner
        .pending
        .borrow_mut()
        .insert((workspace, document));
    let (handle, editor) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| {
                crate::shared::editor::DocumentEditor::new(
                    backend, workspace, document, "Plan", window, cx,
                )
            })
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    // Nothing can be typed while the document is fetched.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("document-title").is_none());
    })
    .unwrap();

    // It arrives and is reported as changed.
    {
        backend.inner.pending.borrow_mut().clear();
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, document), "Fetched text".to_owned());
    }
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.refresh(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("document-title").visible());
    })
    .unwrap();
    let shown = cx.read(|cx| editor.read(cx).body().read(cx).value().to_string());
    assert_eq!(shown, "Fetched text");
}

#[gpui_kit::test]
fn search_says_while_documents_wait_to_be_indexed(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    {
        backend.inner.workspaces.borrow_mut().push(WorkspaceItem {
            workspace,
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        backend.inner.documents.borrow_mut().insert(
            workspace,
            vec![DocumentItem {
                resource: document,
                title: "Plan".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, document), "Goals for the quarter".into());
        backend.inner.unindexed.set(5);
    }
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("view-search", cx);
        window.render_frame(cx);
        window.click("search", cx);
        window.input("Goals", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("search-indexing").label(),
            Some("Indexing documents — results may be incomplete (5 left)")
        );
    })
    .unwrap();
    assert_eq!(cx.read(|cx| workbench.read(cx).unindexed), 5);
    assert_eq!(
        cx.read(|cx| workbench.read(cx).result_titles()),
        vec!["Plan".to_owned()]
    );

    // The search runs again while indexing goes on, and the line goes once
    // nothing waits.
    backend.inner.unindexed.set(0);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("search-indexing").is_none());
    })
    .unwrap();
}

thread_local! {
    /// The documents the fake backend was asked to publish, with what.
    static PUBLISHED: RefCell<Vec<(ItemId, crate::shared::manage::Publish)>> =
        const { RefCell::new(Vec::new()) };
}

impl crate::shared::manage::Manage for Fake {
    fn share_links(&self, _: ItemId) -> Reply<crate::shared::manage::Links> {
        later(Ok(self.extra.borrow().links.clone()))
    }

    fn can_publish(&self, _: ItemId, _: ItemId) -> Reply<bool> {
        later(Ok(true))
    }

    fn publication_draft(
        &self,
        _: ItemId,
        _: ItemId,
    ) -> Reply<crate::shared::manage::PublicationDraft> {
        later(Ok(crate::shared::manage::PublicationDraft {
            title: "Plan".to_owned(),
            markdown: "# Plan\n\n```mermaid\ngraph TD\n```\n\n```math\nbad\n```\n".to_owned(),
        }))
    }

    fn publish(
        &self,
        _: ItemId,
        resource: ItemId,
        publish: crate::shared::manage::Publish,
    ) -> Reply<String> {
        PUBLISHED.with_borrow_mut(|published| published.push((resource, publish)));
        later(Ok("https://refmd.test/p/plan".to_owned()))
    }

    fn publication(
        &self,
        _: ItemId,
        _: ItemId,
    ) -> Reply<Option<crate::shared::manage::PublicationState>> {
        later(Ok(self.extra.borrow().publication.clone()))
    }
}

/// Draws `mermaid` blocks as a small SVG and fails on `math`.
struct FakeRenderer;

impl crate::shared::preview::BlockRenderer for FakeRenderer {
    fn renders(&self, language: &str) -> bool {
        matches!(language, "mermaid" | "math")
    }
    fn get(&self, language: &str, _source: &str, theme: &str) -> crate::shared::preview::Rendered {
        // Publications are drawn in the light theme of published pages.
        assert!(theme.contains("\"light\""));
        match language {
            "mermaid" => crate::shared::preview::Rendered::from_svg(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#0969da"/></svg>"##,
            ),
            _ => crate::shared::preview::Rendered::Failed("the formula doesn't parse".to_owned()),
        }
    }
    fn generation(&self) -> u64 {
        0
    }
    fn busy(&self) -> bool {
        false
    }
}

/// Publishing stores the document as plaintext, so it happens only when
/// the person confirms it, not when the button is pressed (F-SHARE-4). The
/// published text carries the diagrams the client draws as images, and
/// says which blocks stayed as code; search engines may list the page only
/// if the person allows it.
#[gpui_kit::test]
fn a_document_is_published_only_after_confirmation(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    let open = |cx: &mut TestAppContext, backend: Rc<Fake>| {
        {
            crate::shared::open_test_window(window_options(), cx, |_, cx| {
                cx.new(|cx| {
                    crate::shared::panels::sharing::SharingPanel::new(
                        backend, workspace, document, cx,
                    )
                    .with_renderer(Some(Arc::new(FakeRenderer)))
                })
            })
            .expect("open test window")
        }
    };
    let (handle, panel) = open(cx, backend.clone());
    cx.run_until_parked();
    let press = |cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, id: &'static str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // Publishing is a page of its own, shown by its tab.
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
        window.render_frame(cx);
        assert!(window.try_find("publish-document").is_none());
        let tab = window
            .find_all_by_label(&crate::i18n::tr("share.publish_section"))
            .into_iter()
            .find(|tab| tab.role() == Some(gpui_kit::Role::Tab))
            .expect("the tab")
            .bounds()
            .center();
        window.pointer_down(tab, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(tab, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).page()),
        crate::shared::panels::sharing::SharePage::Publish
    );

    // Pressing Publish asks; cancelling publishes nothing.
    press(cx, handle, "publish-document");
    assert!(PUBLISHED.with_borrow(Vec::is_empty));
    press(cx, handle, "cancel");
    assert!(PUBLISHED.with_borrow(Vec::is_empty));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ok").is_none());
    })
    .unwrap();

    // Confirming publishes the document, once: the diagram as a PNG image,
    // the formula that couldn't be drawn as code, and not listed.
    press(cx, handle, "publish-document");
    press(cx, handle, "ok");
    let published = PUBLISHED.with_borrow(Clone::clone);
    assert_eq!(published.len(), 1);
    let (resource, publish) = &published[0];
    assert_eq!(*resource, document);
    assert_eq!(publish.title, "Plan");
    assert!(
        publish
            .markdown
            .starts_with("# Plan\n\n![mermaid: graph TD](data:image/png;base64,iVBORw0K"),
        "{}",
        &publish.markdown[..60]
    );
    assert!(publish.markdown.ends_with("```math\nbad\n```\n"));
    assert!(!publish.listed);
    assert_eq!(publish.language, "en");
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.published(), Some("https://refmd.test/p/plan"));
        let message = panel.message().unwrap();
        assert!(message.starts_with("Published as a plaintext web page."));
        assert!(
            message.ends_with("couldn't be drawn: math on line 7."),
            "{message}"
        );
    });

    // Reopened, the panel shows the publication as the server reports it;
    // the choice about search engines is what the next publication sends.
    backend.extra.borrow_mut().publication = Some(crate::shared::manage::PublicationState {
        url: "https://refmd.test/p/plan".to_owned(),
        listed: true,
    });
    let (handle, panel) = open(cx, backend.clone());
    cx.run_until_parked();
    cx.update(|cx| {
        panel.update(cx, |panel, cx| {
            panel.show_page(crate::shared::panels::sharing::SharePage::Publish, cx)
        })
    });
    cx.read(|cx| {
        assert!(panel.read(cx).listed());
        assert_eq!(
            panel.read(cx).published(),
            Some("https://refmd.test/p/plan")
        );
    });
    press(cx, handle, "publish-listed");
    assert!(!cx.read(|cx| panel.read(cx).listed()));
    press(cx, handle, "publish-listed");
    press(cx, handle, "publish-document");
    press(cx, handle, "ok");
    let published = PUBLISHED.with_borrow(Clone::clone);
    assert_eq!(published.len(), 2);
    assert!(published[1].1.listed);
}

#[gpui_kit::test]
fn documents_this_device_may_not_change_are_read_only(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    {
        backend.inner.workspaces.borrow_mut().push(WorkspaceItem {
            workspace,
            name: Some("Team".into()),
            pending: false,
            can_edit: false,
            personal: true,
            permissions: 0,
            owned_by_other: false,
            owner_name: None,
        });
        backend.inner.documents.borrow_mut().insert(
            workspace,
            vec![DocumentItem {
                resource: document,
                title: "Plan".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, document), "Hello".into());
    }
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(document, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();

    // The document says it is read only, and no document is created here.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("read-only-notice").visible());
        assert!(window.try_find("new-document").is_none());
        window.click("document-title", cx);
        window.input("Renamed", cx);
        let body = workbench
            .read(cx)
            .editor
            .as_ref()
            .unwrap()
            .read(cx)
            .body()
            .clone();
        body.update(cx, |body, cx| body.focus(window, cx));
        window.input(" more", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(crate::shared::editor::SAVE_DELAY * 4);
    cx.run_until_parked();
    let editor = cx.read(|cx| workbench.read(cx).editor.clone().unwrap());
    cx.read(|cx| {
        let editor = editor.read(cx);
        assert!(!editor.editable());
        assert_eq!(editor.body().read(cx).value().as_ref(), "Hello");
        assert_eq!(editor.title_input().read(cx).value().as_ref(), "Plan");
        assert!(!workbench.read(cx).can_edit_open(cx));
    });
    assert_eq!(
        backend
            .inner
            .texts
            .borrow()
            .get(&(workspace, document))
            .map(String::as_str),
        Some("Hello"),
        "nothing was saved"
    );

    // Rendered editing shows the document without opening its blocks.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_mode(crate::shared::layout::Mode::Rendered, window, cx);
        });
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .expect("rendered editor");
        rendered.update(cx, |rendered, cx| rendered.edit_unit(0, true, window, cx));
        window.render_frame(cx);
        assert!(window.find("read-only-notice").visible());
        assert!(window.try_find("rendered-source").is_none());
    })
    .unwrap();
    cx.run_until_parked();

    // Given the right to edit, the document can be changed again.
    backend.inner.workspaces.borrow_mut()[0].can_edit = true;
    cx.update(|cx| workbench.update(cx, |workbench, cx| workbench.refresh_lists(cx)));
    cx.run_until_parked();
    assert!(cx.read(|cx| editor.read(cx).editable()));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("read-only-notice").is_none());
        assert!(window.find("new-document").visible());
    })
    .unwrap();
}

/// A document opened in rendered editing before its text was read shows the
/// text rendered once it arrives, rather than an empty block being edited
/// in place of its first one; an empty document is edited at once.
#[gpui_kit::test]
fn rendered_editing_shows_text_that_arrives_after_it_opens(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    backend
        .inner
        .pending
        .borrow_mut()
        .insert((workspace, document));
    let (handle, (editor, rendered)) = {
        let backend = backend.clone();
        let mut made = None;
        let (handle, _) = crate::shared::open_test_window(window_options(), cx, |window, cx| {
            let editor = cx.new(|cx| {
                crate::shared::editor::DocumentEditor::new(
                    backend.clone(),
                    workspace,
                    document,
                    "Plan",
                    window,
                    cx,
                )
            });
            let rendered = cx.new(|cx| {
                crate::shared::rendered::RenderedEditor::new(backend, editor.clone(), window, cx)
            });
            made = Some((editor, rendered.clone()));
            rendered
        })
        .expect("open test window");
        (handle, made.unwrap())
    };
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(rendered.read(cx).active_range(), Some(0..0)));
    {
        backend.inner.pending.borrow_mut().clear();
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, document), "# Plan\n\nGoals".to_owned());
    }
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.refresh(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let rendered = rendered.read(cx);
        assert_eq!(rendered.active_range(), None);
        assert_eq!(rendered.units().len(), 3);
    });
}

#[gpui_kit::test]
fn quick_open_supports_fzf_syntax_ctrl_navigation_and_live_preview(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, _events) = Fake::new();
    let workspace = ItemId([1; 16]);
    let doc_draft = ItemId([2; 16]);
    let doc_protocol = ItemId([3; 16]);
    let doc_retro = ItemId([4; 16]);
    {
        backend.inner.workspaces.borrow_mut().push(WorkspaceItem {
            workspace,
            name: Some("Engineering".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: u16::MAX,
            owned_by_other: false,
            owner_name: None,
        });
        backend.inner.documents.borrow_mut().insert(
            workspace,
            vec![
                DocumentItem {
                    resource: doc_draft,
                    title: "Sync Draft".into(),
                    kind: "markdown".into(),
                    parent: None,
                    trashed: None,
                },
                DocumentItem {
                    resource: doc_protocol,
                    title: "Sync Protocol".into(),
                    kind: "markdown".into(),
                    parent: None,
                    trashed: None,
                },
                DocumentItem {
                    resource: doc_retro,
                    title: "Q4 Retrospective".into(),
                    kind: "markdown".into(),
                    parent: None,
                    trashed: None,
                },
            ],
        );
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, doc_draft), "Scratch draft text".into());
        backend.inner.texts.borrow_mut().insert(
            (workspace, doc_protocol),
            "# Sync Protocol\n\nEnd-to-end encrypted state sync.".into(),
        );
        backend
            .inner
            .texts
            .borrow_mut()
            .insert((workspace, doc_retro), "Quarterly milestones".into());
    }
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Open Quick Open (`fzf --preview` modal): both the modal and preview pane appear.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| wb.go_to_document(window, cx));
        window.render_frame(cx);
        assert!(window.find("quick-open-modal").visible());
        assert!(window.find("quick-open-preview").visible());

        // Navigate with fzf keys (`ctrl-n`, `ctrl-p`, `ctrl-j`, `ctrl-k`) and
        // filter with extended syntax (`sync !draft`) before confirming.
        window.press("ctrl-n", cx);
        window.render_frame(cx);
        window.press("ctrl-p", cx);
        window.render_frame(cx);
        window.press("ctrl-j", cx);
        window.render_frame(cx);
        window.press("ctrl-k", cx);
        window.render_frame(cx);

        window.input("sync !draft", cx);
        window.render_frame(cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Confirming opened `Sync Protocol` (excluding `Sync Draft`) and dismissed the modal.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("quick-open-modal").is_none());
        let active = workbench
            .read(cx)
            .active_tab()
            .map(|tab| tab.editor.read(cx).resource());
        assert_eq!(active, Some(doc_protocol));

        // Opening Quick Open again and pressing Escape dismisses without changing the tab.
        workbench.update(cx, |wb, cx| wb.go_to_document(window, cx));
        window.render_frame(cx);
        assert!(window.find("quick-open-modal").visible());
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("quick-open-modal").is_none());
        let still_active = workbench
            .read(cx)
            .active_tab()
            .map(|tab| tab.editor.read(cx).resource());
        assert_eq!(still_active, Some(doc_protocol));
    })
    .unwrap();
}

#[gpui_kit::test]
fn share_tabs_and_link_rows_stay_readable_and_switch_pages(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::component::button::Button;
    use gpui_kit::component::popover::Popover;
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    use gpui_kit::{
        Anchor, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
        Styled as _, div,
    };

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (backend, _events) = Fake::new();
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    backend.extra.borrow_mut().links = crate::shared::manage::Links {
        links: vec![crate::shared::manage::LinkItem {
            link: ItemId([9; 16]),
            resource: document,
            level: crate::shared::manage::ShareLevel::Edit,
            has_secret: true,
            expires: None,
            guest_limit: None,
            invitee_name: None,
        }],
        can_share: true,
    };
    let panel_slot: Rc<
        RefCell<Option<gpui_kit::Entity<crate::shared::panels::sharing::SharingPanel<Fake>>>>,
    > = Rc::new(RefCell::new(None));
    let panel_capture = panel_slot.clone();
    let (handle, _) = crate::shared::open_test_window(window_options(), cx, move |_, cx| {
        let panel = cx.new(|cx| {
            crate::shared::panels::sharing::SharingPanel::new(backend, workspace, document, cx)
                .with_renderer(Some(Arc::new(FakeRenderer)))
        });
        *panel_capture.borrow_mut() = Some(panel.clone());
        struct PopoverHost(gpui_kit::Entity<crate::shared::panels::sharing::SharingPanel<Fake>>);
        impl gpui_kit::Render for PopoverHost {
            fn render(
                &mut self,
                _window: &mut gpui_kit::Window,
                cx: &mut gpui_kit::Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                let view = self.0.clone();
                div()
                    .size_full()
                    .bg(cx.theme().background)
                    .p_4()
                    .flex()
                    .justify_end()
                    .items_start()
                    .child(
                        Popover::new("share-popover")
                            .anchor(Anchor::TopRight)
                            .trigger(Button::new("share-trigger").label("Share"))
                            .open(true)
                            .content(move |_, window, _| {
                                let height = (window.viewport_size().height * 0.85).max(px(240.));
                                let width = (window.rem_size() * 26.)
                                    .min((window.viewport_size().width - px(24.)).max(px(260.)));
                                gpui_kit::component::v_flex()
                                    .w(width)
                                    .max_h(height)
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .child(crate::i18n::tr("sharing.page")),
                                    )
                                    .child(
                                        div()
                                            .id("share-content")
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .child(view.clone()),
                                    )
                            }),
                    )
            }
        }
        cx.new(|_| PopoverHost(panel))
    })
    .expect("open test window");
    cx.run_until_parked();
    let panel = panel_slot.borrow().clone().expect("panel");

    let (links_tab_center, publish_tab_center) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let tabs = window.find_all_by_role(gpui_kit::Role::Tab);
            assert_eq!(tabs.len(), 2, "expected Links and Publish tabs");
            assert_eq!(
                tabs[0].label(),
                Some(crate::i18n::tr("share.tab_links").as_ref())
            );
            assert_eq!(
                tabs[1].label(),
                Some(crate::i18n::tr("share.publish_section").as_ref())
            );
            let b0 = tabs[0].bounds();
            let b1 = tabs[1].bounds();
            assert!(b0.size.width > px(100.) && b0.size.height >= px(24.));
            assert!(b1.size.width > px(100.) && b1.size.height >= px(24.));
            assert!((b0.size.width - b1.size.width).abs() <= px(2.));
            (b0.center(), b1.center())
        })
        .unwrap();

    // Switch to Publish and back to Links through the segmented tabs.
    cx.update_window(handle, |_, window, cx| {
        window.pointer_down(publish_tab_center, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(publish_tab_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).page()),
        crate::shared::panels::sharing::SharePage::Publish
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.pointer_down(links_tab_center, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(links_tab_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).page()),
        crate::shared::panels::sharing::SharePage::Links
    );
}

#[gpui_kit::test]
fn extract_to_new_note_preserves_source_text_when_set_text_fails(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let (backend, _events) = Fake::new();
    let workspace = ItemId([1; 16]);
    let source_doc = ItemId([2; 16]);
    let original = "Keep this intro.\nImportant paragraph to extract.\nKeep this outro.";
    let extract_start = original.find("Important").unwrap();
    let extract_end = extract_start + "Important paragraph to extract.".len();
    backend
        .inner
        .add_workspace(crate::testing::workspace_item(workspace, "WS"));
    backend.inner.add_document(
        workspace,
        crate::testing::document_item(source_doc, "Source"),
        original,
    );
    let backend_for_hook = backend.inner.clone();
    backend.inner.on_set_text(move |ws, res, text| {
        if res != source_doc {
            return later(Err("write failed".to_owned()));
        }
        backend_for_hook.texts.borrow_mut().insert((ws, res), text);
        later(Ok(()))
    });

    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(source_doc, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.extract_to_new_note(
                workspace,
                source_doc,
                "Extracted".to_owned(),
                original[extract_start..extract_end].to_owned(),
                extract_start..extract_end,
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    let editor_text = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .body()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(
        editor_text, original,
        "source editor text must remain intact when writing the extracted note fails"
    );
    assert_eq!(
        backend.inner.document_text_sync(workspace, source_doc),
        original,
        "source document in backend must not be overwritten on failed extraction"
    );
}

#[gpui_kit::test]
fn empty_workbench_shows_syncing_until_caught_up(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::bind_keys(cx);
    });
    let (backend, events) = Fake::new();
    let (handle, _workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Online arrives immediately after account channel join, before workspaces
    // finish catching up.
    events
        .unbounded_send(BackendEvent::Status(Status::Online))
        .unwrap();
    cx.run_until_parked();
    let (hint, status) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            (
                window.find("empty-hint").label().map(str::to_owned),
                window.find("sync-status").label().map(str::to_owned),
            )
        })
        .unwrap();
    assert_eq!(
        hint.as_deref(),
        Some(crate::i18n::tr("workbench.syncing_workspaces_hint").as_ref())
    );
    assert_eq!(
        status.as_deref(),
        Some(crate::i18n::tr("status.syncing").as_ref())
    );

    // Once initial catch-up finishes with zero workspaces, show the true empty
    // state and "Synced".
    events.unbounded_send(BackendEvent::CaughtUp).unwrap();
    cx.run_until_parked();
    let (hint, status) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            (
                window.find("empty-hint").label().map(str::to_owned),
                window.find("sync-status").label().map(str::to_owned),
            )
        })
        .unwrap();
    assert_eq!(
        hint.as_deref(),
        Some(crate::i18n::tr("workbench.no_workspaces_hint").as_ref())
    );
    assert_eq!(
        status.as_deref(),
        Some(crate::i18n::tr("status.synced").as_ref())
    );
}

mod sync;
