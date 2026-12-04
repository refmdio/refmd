//! The RefMD application: the desktop client on native targets, and the web
//! client's shell in the browser.

#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
pub mod shared;
#[cfg(target_arch = "wasm32")]
mod web;
// The web client's backend; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
mod web_backend;

use gpui_kit::*;

actions!(
    refmd,
    [
        /// Creates a document in the current workspace.
        NewDocument,
        /// Creates a folder in the current workspace.
        NewFolder,
        /// Creates a workspace.
        NewWorkspace,
        /// Moves focus to the search field.
        FocusSearch,
        /// Switches the open document between its text and its preview.
        TogglePreview,
        /// Quits the application.
        Quit,
    ]
);

/// The key bindings of the application.
pub fn bind_keys(cx: &mut App) {
    // Command on macOS, Control elsewhere.
    #[cfg(target_os = "macos")]
    let keys = ["cmd-n", "cmd-shift-n", "cmd-k", "cmd-q", "cmd-/"];
    #[cfg(not(target_os = "macos"))]
    let keys = ["ctrl-n", "ctrl-shift-n", "ctrl-k", "ctrl-q", "ctrl-/"];
    cx.bind_keys([
        KeyBinding::new(keys[0], NewDocument, None),
        KeyBinding::new(keys[1], NewFolder, None),
        KeyBinding::new(keys[2], FocusSearch, None),
        KeyBinding::new(keys[3], Quit, None),
        KeyBinding::new(keys[4], TogglePreview, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

/// The smallest window in which every screen keeps its primary task.
pub fn minimum_window_size() -> Size<Pixels> {
    size(px(720.), px(480.))
}

/// Initializes GPUI Kit and opens the application window.
pub fn open(cx: &mut App) {
    init(cx);
    bind_keys(cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1180.), px(780.)),
            cx,
        ))),
        window_min_size: Some(minimum_window_size()),
        titlebar: Some(TitlebarOptions {
            title: Some("RefMD".into()),
            ..Default::default()
        }),
        ..Default::default()
    };

    #[cfg(not(target_arch = "wasm32"))]
    open_window(options, cx, |window, cx| {
        let platform = desktop::Platform::system();
        cx.new(|cx| desktop::RefmdApp::new(platform, window, cx))
    })
    .expect("failed to open the application window");

    #[cfg(target_arch = "wasm32")]
    open_window(options, cx, |window, cx| {
        cx.new(|cx| web::WebShell::new(window, cx))
    })
    .expect("failed to open the application window");

    cx.activate(true);
}
