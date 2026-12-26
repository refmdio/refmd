use std::sync::Arc;

use super::attachments::fit_image_size;
use super::{NoRenderer, Preview, RENDER_WIDTH, fenced_language, svg_size};

/// Links in a document's preview follow the client's link policy rather
/// than opening whatever the text names.
#[gpui_kit::test]
fn preview_links_do_not_open_scripts_or_unconfirmed_addresses(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    struct Probe(gpui_kit::Entity<Preview>);
    impl gpui_kit::Render for Probe {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{
                InteractiveElement as _, ParentElement as _, Styled as _, TestSupportExt as _,
            };
            gpui_kit::div()
                .id("probe")
                .test_support()
                .size_full()
                .child(self.0.clone())
        }
    }
    let click = |cx: &mut gpui_kit::TestAppContext, text: &'static str| {
        let (handle, _) = crate::shared::open_test_window(Default::default(), cx, |_, cx| {
            let preview = cx.new(|cx| Preview::new(text, Arc::new(NoRenderer), cx));
            cx.new(|_| Probe(preview))
        })
        .expect("open test window");
        // The text starts inside the column's padding.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click_at(
                "preview-content",
                gpui_kit::point(gpui_kit::px(38.), gpui_kit::px(10.)),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        handle
    };
    click(cx, "[run](javascript:alert(1))");
    assert_eq!(cx.opened_url(), None);
    let handle = click(cx, "[site](https://example.com/page)");
    assert_eq!(cx.opened_url(), None, "opened without asking");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/page"));
}

#[test]
fn reads_svg_sizes() {
    assert_eq!(
        svg_size(r#"<svg width="100" height="50px" viewBox="0 0 10 5">"#),
        (100., 50.)
    );
    assert_eq!(
        svg_size(r#"<svg viewBox="0 0 1440 300">"#),
        (RENDER_WIDTH as f32, 150.)
    );
    assert_eq!(svg_size("<svg>"), (RENDER_WIDTH as f32, 200.));
}

#[test]
fn links_attachments_as_images_or_files() {
    let id = crate::shared::model::ItemId([1; 16]);
    let mut map = std::collections::BTreeMap::new();
    map.insert("attachments/Photo.PNG".to_owned(), id);
    assert_eq!(
        super::attachment_link("Photo.PNG", "./attachments/Photo.PNG"),
        "![Photo.PNG](./attachments/Photo.PNG)"
    );
    assert_eq!(
        super::attachment_link("notes [v2].pdf", "./attachments/notes-v2.pdf"),
        "[notes v2.pdf](./attachments/notes-v2.pdf)"
    );
    assert_eq!(
        super::resolve_attachment("./attachments/Photo.PNG", &map),
        Some(id)
    );
    assert_eq!(
        super::resolve_attachment("attachments/Photo.PNG", &map),
        Some(id)
    );
    assert_eq!(
        super::image_format(b"GIF89a"),
        Some(gpui_kit::ImageFormat::Gif)
    );
    assert_eq!(super::image_format(b"plain"), None);
}

#[test]
fn finds_the_language_of_fenced_blocks() {
    assert_eq!(
        fenced_language("```Mermaid\ngraph TD"),
        Some("mermaid".into())
    );
    assert_eq!(fenced_language("~~~ math\nx"), Some("math".into()));
    assert_eq!(fenced_language("# Title"), None);
}

#[test]
fn fit_image_size_clamps_large_images_and_honors_explicit_dimensions() {
    // 4K screenshot scales down to readable column width preserving 16:9.
    let (w, h) = fit_image_size(3840., 2160., 640., None, None);
    assert_eq!((w, h), (640., 360.));

    // Small image stays at natural size.
    let (w, h) = fit_image_size(200., 100., 640., None, None);
    assert_eq!((w, h), (200., 100.));

    // Explicit width scales height proportionally.
    let (w, h) = fit_image_size(1200., 600., 640., Some(300), None);
    assert_eq!((w, h), (300., 150.));

    // Explicit WxH clamps if width exceeds column width.
    let (w, h) = fit_image_size(1200., 600., 640., Some(1280), Some(640));
    assert_eq!((w, h), (640., 320.));

    // Explicit WxH within column width is preserved.
    let (w, h) = fit_image_size(1200., 600., 640., Some(400), Some(250));
    assert_eq!((w, h), (400., 250.));
}

#[test]
fn parses_embed_fragments() {
    assert_eq!(
        super::parse_embed_fragment("./attachments/doc.pdf#page=3&height=420"),
        (Some("page=3&height=420".into()), Some(420))
    );
    assert_eq!(
        super::parse_embed_fragment("./attachments/doc.pdf#height=50"),
        (Some("height=50".into()), None)
    );
    assert_eq!(
        super::parse_embed_fragment("./attachments/doc.pdf"),
        (None, None)
    );
}

#[gpui_kit::test]
fn attached_image_exposes_download_and_opens_lightbox_with_zoom(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;

    struct StaticImage(super::Rendered);
    impl super::AttachedImages for StaticImage {
        fn get(&self, _: crate::shared::model::ItemId) -> super::Rendered {
            self.0.clone()
        }
        fn ready(&self, _: crate::shared::model::ItemId) -> bool {
            true
        }
        fn generation(&self) -> u64 {
            1
        }
        fn busy(&self) -> bool {
            false
        }
    }

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });

    let id = crate::shared::model::ItemId([9; 16]);
    let mut attachments = std::collections::BTreeMap::new();
    attachments.insert("attachments/diagram.svg".to_owned(), id);
    let rendered = super::Rendered::from_svg(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"></svg>"#,
    );

    let (handle, _) = crate::shared::open_test_window(Default::default(), cx, |_, cx| {
        cx.new(|cx| {
            let mut p = Preview::new(
                "![Diagram](./attachments/diagram.svg)",
                Arc::new(NoRenderer),
                cx,
            )
            .with_images(Arc::new(StaticImage(rendered)));
            p.set_attachments(attachments, cx);
            p
        })
    })
    .expect("open test window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(gpui_kit::ElementId::NamedInteger(
                    "attached-image-download".into(),
                    0
                ))
                .is_some(),
            "attached image should render a download button"
        );
        window.click(
            gpui_kit::ElementId::NamedInteger("attached-image-open".into(), 0),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("image-lightbox").is_some(),
            "clicking an attached image should open the lightbox preview"
        );
        window.click("lightbox-zoom-in", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("lightbox-reset-icon").is_some(),
            "zooming in should reveal the reset zoom control"
        );
        assert!(
            window.try_find("lightbox-download").is_some(),
            "attached image lightbox should include a download button"
        );
    })
    .unwrap();
}
