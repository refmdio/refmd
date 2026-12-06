//! Share links with an expiry, a guest limit, or as an invitation for one
//! named guest, made in the sharing panel (F-SHARE-2).

use std::rc::Rc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::document::KIND_MARKDOWN;

use super::tests::{init, local_backend, window_options};
use super::workbench::Workbench;

#[gpui_kit::test]
fn links_expire_limit_their_guests_and_invite_a_named_guest(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let (handle, workbench) = cx.update(|cx| {
        let backend = Rc::clone(&backend);
        gpui_kit::open_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        });
        window.render_frame(cx);
        crate::shared::reveal(window, "share-document", cx);
        window.click("share-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Sharing opens in a popover under the button, not in a dialog.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(!gpui_kit::component::WindowExt::has_active_dialog(
            window, cx
        ));
        let button = window.find("share-document").bounds();
        assert!(window.find("share-content").bounds().top() > button.bottom());
    })
    .unwrap();
    let type_into = |cx: &mut TestAppContext, field: &str, text: &str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            crate::shared::reveal(window, field.to_owned(), cx);
            window.click(field.to_owned(), cx);
            window.press("ctrl-a", cx);
            window.input(text, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // A link that opens for seven days, for at most three guests.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, ("share-expiry-option", 2usize), cx);
        window.click(("share-expiry-option", 2usize), cx);
    })
    .unwrap();
    type_into(cx, "share-guest-limit", "3");
    let before = crate::shared::text::now_millis();
    cx.update_window(handle, |_, window, cx| {
        crate::shared::reveal(window, "create-link", cx);
        window.click("create-link", cx)
    })
    .unwrap();
    cx.run_until_parked();

    // A limit of none is refused with a message.
    type_into(cx, "share-guest-limit", "0");
    cx.update_window(handle, |_, window, cx| {
        crate::shared::reveal(window, "create-link", cx);
        window.click("create-link", cx)
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).share_panel().unwrap().clone());
    let message = cx.read(|cx| panel.read(cx).message().map(str::to_owned));
    assert!(
        message
            .as_deref()
            .is_some_and(|message| message.contains("1")),
        "{message:?}"
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "share-guest-limit", cx);
        window.click("share-guest-limit", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
    })
    .unwrap();

    // An invitation for one named guest, who must be named.
    cx.update_window(handle, |_, window, cx| {
        crate::shared::reveal(window, ("share-expiry-option", 0usize), cx);
        window.click(("share-expiry-option", 0usize), cx);
        crate::shared::reveal(window, ("share-audience-option", 1usize), cx);
        window.click(("share-audience-option", 1usize), cx);
        window.render_frame(cx);
        crate::shared::reveal(window, "create-link", cx);
        window.click("create-link", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let message = cx.read(|cx| panel.read(cx).message().map(str::to_owned));
    assert_eq!(message.as_deref(), Some("Enter the guest's name."));
    type_into(cx, "share-invitee", "Carol");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The guest limit gives way to the invitation's single guest.
        assert!(window.try_find("share-guest-limit").is_none());
        crate::shared::reveal(window, ("share-level-option", 1usize), cx);
        window.click(("share-level-option", 1usize), cx);
        crate::shared::reveal(window, "create-link", cx);
        window.click("create-link", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let links = engine.lock().unwrap().share_links(workspace).unwrap();
    assert_eq!(links.len(), 2, "{links:?}");
    let limited = links
        .iter()
        .find(|link| link.invitee_name.is_none())
        .unwrap();
    assert_eq!(limited.guest_limit, Some(3));
    let expires = limited.expires.unwrap();
    let week = 7 * 86_400_000;
    assert!(expires >= before + week && expires < before + week + 60_000);
    let invitation = links
        .iter()
        .find(|link| link.invitee_name.is_some())
        .unwrap();
    assert_eq!(invitation.invitee_name.as_deref(), Some("Carol"));
    assert_eq!(invitation.guest_limit, Some(1));
    assert_eq!(invitation.expires, None);
    assert_eq!(
        invitation.level,
        refmd_protocol::authorization::ShareLevel::Comment
    );

    // The list describes each link.
    let shown: Vec<(Option<u32>, Option<String>)> = cx.read(|cx| {
        panel
            .read(cx)
            .links()
            .iter()
            .map(|link| (link.guest_limit, link.invitee_name.clone()))
            .collect()
    });
    assert!(shown.contains(&(Some(3), None)));
    assert!(shown.contains(&(Some(1), Some("Carol".into()))));
}
