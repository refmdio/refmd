//! Tests of attached files' kinds, sizes, and text previews.

use super::{
    AttachmentKind, AttachmentStatus, TextPreview, code_block, describe_size, first_lines,
    format_size, media_type, name_in,
};

#[test]
fn kinds_come_from_names_and_from_contents_when_names_say_nothing() {
    assert_eq!(AttachmentKind::of("Report.PDF", None), AttachmentKind::Pdf);
    assert_eq!(
        AttachmentKind::of("budget.xlsx", None),
        AttachmentKind::Spreadsheet
    );
    assert_eq!(
        AttachmentKind::of("talk.pptx", None),
        AttachmentKind::Presentation
    );
    assert_eq!(
        AttachmentKind::of("backup.tar.gz", None),
        AttachmentKind::Archive
    );
    assert_eq!(AttachmentKind::of("song.flac", None), AttachmentKind::Audio);
    assert_eq!(AttachmentKind::of("clip.webm", None), AttachmentKind::Video);
    assert_eq!(AttachmentKind::of("main.rs", None), AttachmentKind::Text);
    assert_eq!(AttachmentKind::of("data.csv", None), AttachmentKind::Text);
    assert_eq!(
        AttachmentKind::of("photo.heic", None),
        AttachmentKind::Image
    );
    assert_eq!(
        AttachmentKind::of("no extension", None),
        AttachmentKind::Other
    );
    assert_eq!(
        AttachmentKind::of("scan", Some(b"%PDF-1.7\n")),
        AttachmentKind::Pdf
    );
    assert_eq!(
        AttachmentKind::of("bundle", Some(b"PK\x03\x04rest")),
        AttachmentKind::Archive
    );
    assert_eq!(
        AttachmentKind::of("movie", Some(b"\0\0\0\x18ftypmp42")),
        AttachmentKind::Video
    );
    // A name decides over contents.
    assert_eq!(
        AttachmentKind::of("notes.txt", Some(b"%PDF-1.7")),
        AttachmentKind::Text
    );
}

#[test]
fn browsers_show_text_files_as_text_and_unknown_files_as_downloads() {
    assert_eq!(media_type("a.pdf"), "application/pdf");
    assert_eq!(media_type("page.html"), "text/plain; charset=utf-8");
    assert_eq!(media_type("image.svg"), "application/octet-stream");
    assert_eq!(media_type("setup.exe"), "application/octet-stream");
}

#[test]
fn sizes_are_shown_in_bytes_kilobytes_and_megabytes() {
    assert_eq!(format_size(1), "1 byte");
    assert_eq!(format_size(900), "900 bytes");
    assert_eq!(format_size(1536), "2 KB");
    assert_eq!(format_size(1_572_864), "1.5 MB");
    assert_eq!(
        describe_size(&AttachmentStatus {
            chunks: 3,
            held: 1,
            size: None
        }),
        "Up to 3.0 MB"
    );
    assert_eq!(
        describe_size(&AttachmentStatus {
            chunks: 1,
            held: 1,
            size: Some(10)
        }),
        "10 bytes"
    );
}

#[test]
fn text_previews_show_only_bounded_utf8_text() {
    assert_eq!(TextPreview::of(b"hello"), TextPreview::Text("hello".into()));
    assert_eq!(TextPreview::of(&[0xff, 0xfe, 0x00]), TextPreview::Binary);
    assert_eq!(TextPreview::of(b"a\0b"), TextPreview::Binary);
    assert_eq!(
        TextPreview::of(&vec![b'a'; super::TEXT_PREVIEW_LIMIT + 1]),
        TextPreview::TooLarge
    );
}

#[test]
fn code_blocks_hold_any_text_without_ending_early() {
    let text = "before\n````\n# not a heading\n````\nafter";
    let block = code_block(text, "markdown");
    assert!(block.starts_with("`````markdown\n"));
    assert!(block.ends_with("\n`````"));
    assert_eq!(code_block("x", ""), "```\nx\n```");
}

#[test]
fn previews_start_with_the_first_lines() {
    let text = "1\n2\n3\n4";
    assert_eq!(first_lines(text, 2), ("1\n2", true));
    assert_eq!(first_lines(text, 4), (text, false));
    assert_eq!(first_lines("1\n2\n", 2), ("1\n2\n", false));
}

#[test]
fn names_come_from_the_links_that_embed_attachments() {
    let text = "Intro [notes v2.pdf](./attachments/notes-v2.pdf) and more";
    assert_eq!(
        name_in(text, "attachments/notes-v2.pdf"),
        Some("notes v2.pdf".into())
    );
    assert_eq!(name_in(text, "attachments/other.pdf"), None);
}

mod workbench {
    //! The cards, actions, and confirmations, through a workbench.

    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use futures::stream::LocalBoxStream;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyView, AnyWindowHandle, AppContext as _, Bounds, Entity, SharedString, TestAppContext,
        WindowBounds, WindowOptions, px, size,
    };

    use super::super::{AttachedFiles, AttachmentSource, AttachmentStatus, Request, activate};
    use crate::shared::layout::Mode;
    use crate::shared::preview::{NoRenderer, Preview};
    use crate::shared::workbench::{Hooks, Workbench};
    use crate::shared::{
        Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, WorkspaceItem,
    };

    const WORKSPACE: ItemId = ItemId([1; 16]);
    const DOCUMENT: ItemId = ItemId([2; 16]);
    const NOTES: ItemId = ItemId([3; 16]);

    fn now<T: 'static>(value: T) -> Reply<T> {
        Box::pin(futures::future::ready(Ok(value)))
    }

    thread_local! {
        /// What the workbench saved and opened: the action, name, and contents.
        static DONE: RefCell<Vec<(&'static str, String, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    }

    /// Attachments whose contents this device holds.
    struct Source;

    impl AttachmentSource for Source {
        fn status(&self, _: ItemId, attachment: ItemId) -> Reply<Option<AttachmentStatus>> {
            now((attachment == NOTES).then_some(AttachmentStatus {
                chunks: 1,
                held: 1,
                size: Some(11),
            }))
        }

        fn data(&self, _: ItemId, attachment: ItemId) -> Reply<Option<Vec<u8>>> {
            now((attachment == NOTES).then(|| b"hello\nworld".to_vec()))
        }
    }

    struct Files;

    impl Backend for Files {
        fn label(&self) -> SharedString {
            "files.example".into()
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
            now(vec![DocumentItem {
                resource: DOCUMENT,
                title: "Plan".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: None,
                trashed: None,
            }])
        }
        fn document_text(&self, _: ItemId, _: ItemId) -> Reply<String> {
            now("# Plan\n\n![notes.txt](./attachments/notes.txt)\n".to_owned())
        }
        fn document_attachments(
            &self,
            _: ItemId,
            _: ItemId,
        ) -> Reply<std::collections::BTreeMap<String, ItemId>> {
            now(std::collections::BTreeMap::from([(
                "attachments/notes.txt".to_owned(),
                NOTES,
            )]))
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
            _: String,
            _: String,
            _: Option<ItemId>,
        ) -> Reply<ItemId> {
            now(DOCUMENT)
        }
        fn set_text(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
            now(())
        }
        fn rename(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
            now(())
        }
        fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
            None
        }
    }

    impl crate::shared::manage::Manage for Files {}

    impl crate::shared::comments::Comments for Files {}

    impl Hooks for Files {
        type Extra = ();

        fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}

        fn markdown_view(
            backend: &Rc<Self>,
            text: SharedString,
            workspace: ItemId,
            _: &mut gpui_kit::Window,
            cx: &mut gpui_kit::App,
        ) -> Option<AnyView> {
            let files = AttachedFiles::new(Self::attachment_source(backend)?, workspace, cx);
            Some(
                cx.new(|cx| Preview::new(text, Arc::new(NoRenderer), cx).with_files(files, cx))
                    .into(),
            )
        }

        fn renders_block(source: &str) -> bool {
            crate::shared::preview::embeds_attachment(source)
        }

        fn set_markdown_attachments(
            view: &AnyView,
            attachments: std::collections::BTreeMap<String, ItemId>,
            cx: &mut gpui_kit::App,
        ) {
            if let Ok(preview) = view.clone().downcast::<Preview>() {
                preview.update(cx, |preview, cx| preview.set_attachments(attachments, cx));
            }
        }

        fn retry_markdown_attachments(view: &AnyView, cx: &mut gpui_kit::App) {
            if let Ok(preview) = view.clone().downcast::<Preview>() {
                preview.update(cx, |preview, cx| preview.retry_missing_attachments(cx));
            }
        }

        fn attachment_source(_: &Rc<Self>) -> Option<Rc<dyn AttachmentSource>> {
            Some(Rc::new(Source))
        }

        fn save_attachment(
            _: &mut Workbench<Self>,
            name: String,
            content: Vec<u8>,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Workbench<Self>>,
        ) {
            DONE.with(|done| done.borrow_mut().push(("save", name, content)));
        }

        fn open_attachment(
            _: &mut Workbench<Self>,
            name: String,
            content: Vec<u8>,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Workbench<Self>>,
        ) -> Result<(), String> {
            DONE.with(|done| done.borrow_mut().push(("open", name, content)));
            Ok(())
        }
    }

    fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workbench<Files>>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let (handle, workbench) = {
            crate::shared::open_test_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(1200.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Workbench::new(Rc::new(Files), window, cx)),
            )
            .expect("open test window")
        };
        cx.run_until_parked();
        (handle, workbench)
    }

    fn step(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
    ) {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            f(window, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn done() -> Vec<(&'static str, String, Vec<u8>)> {
        DONE.with(|done| done.borrow_mut().drain(..).collect())
    }

    /// A file linked alone in its paragraph shows as a card with its text;
    /// saving and opening ask first, and links to attachments in text show
    /// the file's actions instead of a refusal.
    #[gpui_kit::test]
    fn attached_files_show_as_cards_and_ask_before_leaving_their_encryption(
        cx: &mut TestAppContext,
    ) {
        let (handle, workbench) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.open_document(DOCUMENT, window, cx);
                workbench.set_mode(Mode::Preview, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        // The preview loads the file's state, then draws its card.
        for _ in 0..3 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        let key = 0usize;
        step(cx, handle, |window, _| {
            assert!(window.find(("attachment-card", key)).visible());
        });
        // The text's own view parses it before it shows.
        for _ in 0..3 {
            step(cx, handle, |_, _| {});
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        step(cx, handle, |window, _| {
            assert!(window.find(("attachment-text", key)).visible());
        });

        // The card and its actions are named by the file (WCAG 4.1.2).
        step(cx, handle, |window, _| {
            let card = window.find(("attachment-card", key));
            assert_eq!(card.role(), Some(gpui_kit::Role::Group));
            assert!(
                card.label()
                    .is_some_and(|label| label.starts_with("notes.txt"))
            );
            let save = window.find(("attachment-card-save", key));
            assert!(
                save.label()
                    .is_some_and(|label| label.ends_with("notes.txt"))
            );
        });

        // Saving asks first; nothing is written until the user agrees. The
        // question is a dialog named by its title.
        step(cx, handle, |window, cx| {
            window.click(("attachment-card-save", key), cx)
        });
        step(cx, handle, |window, _| {
            use gpui_kit::test::TestQueryExt as _;
            let dialogs: Vec<Option<String>> = window
                .elements()
                .into_iter()
                .filter(|node| {
                    matches!(
                        node.role(),
                        Some(gpui_kit::Role::Dialog | gpui_kit::Role::AlertDialog)
                    )
                })
                .map(|node| node.label().map(str::to_owned))
                .collect();
            assert!(
                !dialogs.is_empty()
                    && dialogs
                        .iter()
                        .all(|label| label.as_ref().is_some_and(|label| !label.is_empty())),
                "{dialogs:?}"
            );
        });
        assert!(done().is_empty());
        step(cx, handle, |window, cx| window.click("ok", cx));
        assert_eq!(
            done(),
            vec![("save", "notes.txt".to_owned(), b"hello\nworld".to_vec())]
        );

        // So does opening it.
        step(cx, handle, |window, cx| {
            window.click(("attachment-card-open", key), cx)
        });
        step(cx, handle, |window, cx| window.click("ok", cx));
        assert_eq!(
            done(),
            vec![("open", "notes.txt".to_owned(), b"hello\nworld".to_vec())]
        );

        // A link in text shows the file with its actions, named as the
        // document names it.
        step(cx, handle, |window, cx| {
            crate::shared::links::activate("./attachments/notes.txt", window, cx)
        });
        step(cx, handle, |window, cx| window.click("attachment-save", cx));
        step(cx, handle, |window, cx| window.click("ok", cx));
        assert_eq!(
            done(),
            vec![("save", "notes.txt".to_owned(), b"hello\nworld".to_vec())]
        );

        // An attachment that can't be had now says so and writes nothing.
        step(cx, handle, |window, cx| {
            activate(
                Some(WORKSPACE),
                ItemId([9; 16]),
                Some("gone.pdf".into()),
                Request::Open,
                window,
                cx,
            )
        });
        step(cx, handle, |window, cx| window.click("ok", cx));
        assert!(done().is_empty());
    }

    #[gpui_kit::test]
    fn attached_files_invalidate_missing_retries_once_manifest_arrives(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicBool, Ordering};

        use super::super::{EmbeddedFile, FileState, TextPreview};

        struct DelayedSource(Arc<AtomicBool>);
        impl AttachmentSource for DelayedSource {
            fn status(&self, _: ItemId, _: ItemId) -> Reply<Option<AttachmentStatus>> {
                let ready = self.0.load(Ordering::Relaxed);
                Box::pin(ready_reply(Ok(ready.then_some(AttachmentStatus {
                    chunks: 1,
                    held: 1,
                    size: Some(5),
                }))))
            }

            fn data(&self, _: ItemId, _: ItemId) -> Reply<Option<Vec<u8>>> {
                let ready = self.0.load(Ordering::Relaxed);
                Box::pin(ready_reply(Ok(ready.then(|| b"hello".to_vec()))))
            }
        }

        fn ready_reply<T>(v: T) -> std::future::Ready<T> {
            std::future::ready(v)
        }

        let arrived = Arc::new(AtomicBool::new(false));
        let files = cx.update(|cx| {
            AttachedFiles::new(Rc::new(DelayedSource(arrived.clone())), WORKSPACE, cx)
        });
        let file = EmbeddedFile {
            attachment: ItemId([4; 16]),
            name: "late.txt".into(),
        };

        assert_eq!(files.get(&file), FileState::Loading);
        cx.run_until_parked();
        assert_eq!(
            files.get(&file),
            FileState::Ready {
                status: None,
                text: None,
            }
        );

        // Once the manifest arrives, invalidating missing entries retries cleanly.
        arrived.store(true, Ordering::Relaxed);
        assert!(cx.update(|cx| files.invalidate_missing(cx)));
        assert_eq!(files.get(&file), FileState::Loading);
        cx.run_until_parked();
        assert_eq!(
            files.get(&file),
            FileState::Ready {
                status: Some(AttachmentStatus {
                    chunks: 1,
                    held: 1,
                    size: Some(5),
                }),
                text: Some(TextPreview::Text("hello".into())),
            }
        );
    }
}
