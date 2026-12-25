//! The RefMD application: the desktop client on native targets, and the web
//! client's shell in the browser.

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod desktop;
pub(crate) mod i18n;
#[cfg(any(test, feature = "perf-harness"))]
pub(crate) mod perf;
pub(crate) mod shared;

pub use shared::icons::AppIcons;
#[cfg(not(target_arch = "wasm32"))]
pub use shared::icons::DesktopAssets;
pub use shared::plugins::icon::load as load_plugin_icon;

// The interface's messages, one catalog per language (locales/<tag>.yml),
// with English for any missing.
rust_i18n::i18n!("locales", fallback = "en");
#[cfg(target_arch = "wasm32")]
mod web;
// The web client's backend; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
mod web_backend;
/// Bundled Latin sans-serif font (`IBM Plex Sans Regular`), used by the web
/// client and by PDF export on both web and desktop.
pub const LATIN_FONT: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf");

/// Bundled Latin semibold sans-serif font (`IBM Plex Sans SemiBold`), used by
/// the web client and by protected dialogs on desktop.
pub const LATIN_SEMIBOLD_FONT: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf");

/// Bundled monospace font (`IBM Plex Mono Regular`), used by the web client
/// and by PDF export on both web and desktop.
pub const MONO_FONT: &[u8] = include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf");

// The manifest of the web client's fonts; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
mod web_fonts;

use gpui_kit::*;

actions!(
    refmd,
    [
        /// Quits the application.
        Quit,
    ]
);

/// The key bindings of the application. The workbench matches the shortcuts
/// of its commands itself, from the keymap the user can change
/// (`shared::commands`).
pub fn bind_keys(cx: &mut App) {
    // Command on macOS, Control elsewhere.
    #[cfg(target_os = "macos")]
    let quit = "cmd-q";
    #[cfg(not(target_os = "macos"))]
    let quit = "ctrl-q";
    let command_context = Some("Command");
    cx.bind_keys([
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new(
            "ctrl-n",
            gpui_kit::base::actions::SelectDown,
            command_context,
        ),
        KeyBinding::new("ctrl-p", gpui_kit::base::actions::SelectUp, command_context),
        KeyBinding::new(
            "ctrl-j",
            gpui_kit::base::actions::SelectDown,
            command_context,
        ),
        KeyBinding::new("ctrl-k", gpui_kit::base::actions::SelectUp, command_context),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

/// Whether shortcuts use the Command key: on macOS, natively or in a
/// browser.
pub fn command_key() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web::on_mac()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        cfg!(target_os = "macos")
    }
}

/// The families of the faces the web client bundles (`bin/web.rs`): the
/// browser has no font database, so the interface names them instead of the
/// platform's.
#[cfg(target_arch = "wasm32")]
const BUNDLED_SANS: &str = "IBM Plex Sans";
#[cfg(target_arch = "wasm32")]
const BUNDLED_MONO: &str = "IBM Plex Mono";

/// Keeps the theme on the bundled faces, also after the theme changes.
#[cfg(target_arch = "wasm32")]
fn keep_bundled_fonts(cx: &mut App) {
    fn apply(cx: &mut App) {
        use gpui_kit::component::Theme;
        // A family the page has, such as one a theme brings (themes section
        // 7), is kept.
        let theme_fonts: std::collections::BTreeSet<String> =
            cx.text_system().all_font_names().into_iter().collect();
        let theme = Theme::global(cx);
        let sans = if theme_fonts.contains(theme.font_family.as_ref()) {
            theme.font_family.clone()
        } else {
            BUNDLED_SANS.into()
        };
        let mono = if theme_fonts.contains(theme.mono_font_family.as_ref()) {
            theme.mono_font_family.clone()
        } else {
            BUNDLED_MONO.into()
        };
        // Only when something changes, since changing the theme notifies
        // those who observe it, this function included.
        if theme.font_family != sans || theme.mono_font_family != mono {
            let theme = Theme::global_mut(cx);
            theme.font_family = sans;
            theme.mono_font_family = mono;
        }
    }
    apply(cx);
    cx.observe_global::<gpui_kit::component::Theme>(apply)
        .detach();
}

/// Keeps the theme's colors accessible whenever the theme changes.
pub fn keep_accessible_colors(cx: &mut App) {
    shared::contrast::keep(cx);
}

/// The display server to connect to on Linux: Wayland when `WAYLAND_DISPLAY`
/// names a socket that exists, else X11 when `DISPLAY` is set, so that a
/// stale `WAYLAND_DISPLAY`, as in a session started over SSH with X
/// forwarding, falls back to X11 instead of failing (requirement 2.1).
#[cfg(target_os = "linux")]
pub fn linux_windowing() -> gpui_kit::WindowingRequest {
    gpui_kit::WindowingRequest::Windowed(
        reachable_display(gpui_kit::GraphicalEnvironment::detect()),
    )
}

/// `environment`, without its Wayland display when that names no socket
/// and an X11 display is set.
#[cfg(target_os = "linux")]
fn reachable_display(
    mut environment: gpui_kit::GraphicalEnvironment,
) -> gpui_kit::GraphicalEnvironment {
    let socket = environment.wayland_display.as_ref().and_then(|name| {
        let name = std::path::Path::new(name);
        if name.is_absolute() {
            Some(name.to_path_buf())
        } else {
            environment
                .xdg_runtime_dir
                .as_ref()
                .map(|directory| std::path::Path::new(directory).join(name))
        }
    });
    let wayland = socket.is_some_and(|socket| socket.exists());
    let x11 = environment
        .x11_display
        .as_ref()
        .is_some_and(|display| !display.is_empty());
    if !wayland && x11 {
        environment.wayland_display = None;
    }
    environment
}

#[cfg(all(test, target_os = "linux"))]
mod display_tests {
    use super::reachable_display;

    fn environment(
        wayland: Option<&str>,
        x11: Option<&str>,
        runtime: &std::path::Path,
    ) -> gpui_kit::GraphicalEnvironment {
        gpui_kit::GraphicalEnvironment {
            wayland_display: wayland.map(Into::into),
            x11_display: x11.map(Into::into),
            xdg_runtime_dir: Some(runtime.as_os_str().to_owned()),
            current_desktop: None,
            activation_token: None,
        }
    }

    #[test]
    fn prefers_wayland_and_falls_back_to_x11() {
        let runtime = tempfile::tempdir().unwrap();
        std::fs::write(runtime.path().join("wayland-1"), b"").unwrap();
        // A Wayland socket that exists is used.
        let chosen = reachable_display(environment(Some("wayland-1"), Some(":0"), runtime.path()));
        assert_eq!(
            chosen.wayland_display.as_deref(),
            Some("wayland-1".as_ref())
        );
        // A stale one gives way to X11.
        let chosen = reachable_display(environment(Some("wayland-9"), Some(":0"), runtime.path()));
        assert_eq!(chosen.wayland_display, None);
        assert_eq!(chosen.x11_display.as_deref(), Some(":0".as_ref()));
        // Without X11 it is kept, and connecting reports the error.
        let chosen = reachable_display(environment(Some("wayland-9"), None, runtime.path()));
        assert_eq!(
            chosen.wayland_display.as_deref(),
            Some("wayland-9".as_ref())
        );
        // An absolute socket path.
        let absolute = runtime.path().join("wayland-1");
        let chosen = reachable_display(environment(absolute.to_str(), Some(":0"), runtime.path()));
        assert!(chosen.wayland_display.is_some());
    }
}

/// The smallest window in which every screen keeps its primary task.
pub fn minimum_window_size() -> Size<Pixels> {
    size(px(720.), px(480.))
}

/// Initializes GPUI Kit and opens the application window.
pub fn open(cx: &mut App) {
    init(cx);
    shared::theme_parts::register_text_fallbacks(cx);
    // The faces protected surfaces are drawn with (themes section 8).
    #[cfg(not(target_arch = "wasm32"))]
    shared::theme_parts::add_pinned_faces(cx);
    keep_accessible_colors(cx);
    shared::code_colors::keep(cx);
    #[cfg(target_arch = "wasm32")]
    keep_bundled_fonts(cx);
    bind_keys(cx);
    #[cfg(not(target_arch = "wasm32"))]
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1180.), px(780.)),
            cx,
        ))),
        window_min_size: Some(minimum_window_size()),
        ..gpui_kit::component::TitleBar::window_options()
    };
    #[cfg(target_arch = "wasm32")]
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
    {
        #[cfg(feature = "perf-harness-desktop")]
        if std::env::var_os("REFMD_PERF_HARNESS").is_some() {
            perf::harness::desktop::open(options, cx);
            cx.activate(true);
            return;
        }
        open_window(options, cx, |window, cx| {
            let platform = desktop::Platform::system();
            desktop::apply_language(&platform);
            desktop::appearance::init(&platform, window, cx);
            cx.new(|cx| desktop::RefmdApp::new(platform, window, cx))
        })
        .detach_and_log_err(cx);
    }

    #[cfg(target_arch = "wasm32")]
    open_window(options, cx, |window, cx| {
        web::appearance::init(window, cx);
        // The page's loading screen gives way once the first frame is drawn.
        window.on_next_frame(|window, _| {
            window.on_next_frame(|_, _| web::remove_loading_screen());
            window.refresh();
        });
        let shell = cx.new(|cx| web::WebShell::new(window, cx));
        #[cfg(feature = "perf-harness-web")]
        perf::harness::web::install(window.window_handle(), shell.clone(), cx);
        shell
    })
    .detach_and_log_err(cx);

    cx.activate(true);
}
