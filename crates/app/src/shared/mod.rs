//! The user interface shared by the desktop and web clients: what it shows
//! and the backend it asks, which the desktop answers from its engine and the
//! web client from its engine worker.

pub mod backend;
pub mod editor;
pub mod panels;
pub mod plugins;
pub mod theme;
pub mod workbench;

// Re-export subsystem modules at `crate::shared::*` so existing imports
// continue to resolve without duplication while the filesystem stays organized
// into six cohesive subsystems.
pub use backend::{attachments, enrollment, features, forks, manage, model, transfer};
pub use editor::{
    comments, comments_host, comments_view, doclinks, export_context, link_preview, links, nvim,
    nvim_config_view, preview, properties, publish, rendered, rendered_markdown, suggestions, tags,
    text, text_input,
};
pub use panels::{
    account_reset, audit, enroll_view, git_sync, git_sync_targets, history, history_diff,
    incompatible, install_ui, settings_view, share_popover,
};
pub use theme::{
    appearance, appearance_view, code_colors, contrast, late_fonts, theme_builtin, theme_fonts,
    theme_package, theme_parts, theme_render, theme_settings, theme_store, theme_style,
    theme_values,
};
pub use workbench::{
    commands, dragging, graph, icons, layout, lists, lru, moving, notifications, open_mode_picker,
    opening, palette, panes, presence, quick_open, scratch, shell, shortcuts, sidebar_tree, tabs,
};

pub use backend::{Backend, Features, Reply, settle_in};
pub use model::{
    BackendEvent, DocumentItem, ItemId, PresenceUpdate, SearchItem, Status, WorkspaceItem,
};

/// Opens the dropdown menu of the button `trigger` and chooses its item
/// labelled `label`, as a person would with the pointer.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn choose_menu_item(
    window: &mut gpui_kit::Window,
    trigger: &'static str,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    window.click(trigger, cx);
    window.render_frame(cx);
    // The item of the menu just opened, not a control elsewhere with the
    // same name, such as a command of the ribbon.
    let menu = format!("popover:dropdown-menu:Name(\"{trigger}\")");
    let items: Vec<_> = window
        .find_all_by_label(label)
        .into_iter()
        .filter(|element| {
            element
                .path()
                .iter()
                .any(|id| matches!(id, gpui_kit::ElementId::Name(name) if *name == menu))
        })
        .collect();
    assert_eq!(items.len(), 1, "one item {label} in the menu of {trigger}");
    let center = items[0].bounds().center();
    window.pointer_down(center, gpui_kit::MouseButton::Left, cx);
    window.pointer_up(center, gpui_kit::MouseButton::Left, cx);
}

/// Scrolls the page of a dialog or popover that holds the control `id`
/// until the whole control is in view, where a click at its middle reaches
/// it.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn reveal(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;
    let id = id.into();
    for _ in 0..40 {
        window.render_frame(cx);
        let Some(control) = window.try_find(id.clone()) else {
            return;
        };
        let Some(page) = ["settings-content", "share-content"]
            .into_iter()
            .find(|page| control.path().contains(&gpui_kit::ElementId::from(*page)))
        else {
            return;
        };
        let (view, control) = (window.find(page).bounds(), control.bounds());
        if control.top() >= view.top() && control.bottom() <= view.bottom() {
            return;
        }
        let delta = if control.top() < view.top() {
            gpui_kit::px(120.)
        } else {
            gpui_kit::px(-120.)
        };
        window.scroll(
            page,
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), delta)),
            cx,
        );
    }
}

/// Opens the settings from their button and shows the page labelled
/// `label`, as a person would with the pointer.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn open_settings_page(
    window: &mut gpui_kit::Window,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;
    window.click("open-settings", cx);
    window.render_frame(cx);
    choose_page(window, label, cx);
}

/// Opens the selected workspace's dialog from its menu and shows the page
/// labelled `label`, as a person would with the pointer.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn open_workspace_page(
    window: &mut gpui_kit::Window,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;
    choose_menu_item(
        window,
        "workspace-menu",
        &crate::i18n::tr("workspace.settings"),
        cx,
    );
    window.render_frame(cx);
    choose_page(window, label, cx);
}

/// Shows the page labelled `label` of the dialog of pages open.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn choose_page(window: &mut gpui_kit::Window, label: &str, cx: &mut gpui_kit::App) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    let page = window
        .find_all_by_role(gpui_kit::Role::Tab)
        .into_iter()
        .find(|tab| tab.label() == Some(label))
        .unwrap_or_else(|| panic!("no page {label}"));
    let center = page.bounds().center();
    window.pointer_down(center, gpui_kit::MouseButton::Left, cx);
    window.pointer_up(center, gpui_kit::MouseButton::Left, cx);
    window.render_frame(cx);
}

/// Synchronously opens a test window wrapped in `gpui_kit::base::Root`.
/// `gpui_kit::open_window` returns an async `Task` requiring a `'static`
/// builder, so tests mount `Root` directly on `TestAppContext` windows.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn open_test_window<V: gpui_kit::Render>(
    options: gpui_kit::WindowOptions,
    cx: &mut gpui_kit::TestAppContext,
    build: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> gpui_kit::Entity<V>,
) -> gpui_kit::Result<(gpui_kit::AnyWindowHandle, gpui_kit::Entity<V>)> {
    let mut content = None;
    let size = options.window_bounds.map(|b| b.get_bounds().size);
    let build = |window: &mut gpui_kit::Window,
                 cx: &mut gpui_kit::Context<gpui_kit::base::Root>| {
        let view = build(window, cx);
        content = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    };
    let window = match size {
        Some(size) => cx.open_window(size, build),
        None => cx.add_window(build),
    };
    Ok((window.into(), content.expect("the window ran its builder")))
}
