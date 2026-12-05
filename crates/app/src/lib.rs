//! The RefMD application: the desktop client on native targets, and the web
//! client's shell in the browser.

#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
pub mod i18n;
pub mod shared;

// The interface's messages (locales/app.yml), with English for any missing.
rust_i18n::i18n!("locales", fallback = "en");
#[cfg(target_arch = "wasm32")]
mod web;
// The web client's backend; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
mod web_backend;
// The manifest of the web client's fonts; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
mod web_fonts;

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

/// The key bindings of the application. The workbench matches the shortcuts
/// of its commands itself, from the keymap the user can change
/// (`shared::commands`).
pub fn bind_keys(cx: &mut App) {
    // Command on macOS, Control elsewhere.
    #[cfg(target_os = "macos")]
    let quit = "cmd-q";
    #[cfg(not(target_os = "macos"))]
    let quit = "ctrl-q";
    cx.bind_keys([KeyBinding::new(quit, Quit, None)]);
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

/// The contrast ratio of two opaque colors (WCAG 2.2).
fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let rgba = Rgba::from(color);
        let channel = |value: f32| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(rgba.r) + 0.7152 * channel(rgba.g) + 0.0722 * channel(rgba.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

/// `color`, made lighter or darker until it reaches `ratio` against each of
/// `backgrounds`, keeping its hue.
fn with_contrast(color: Hsla, backgrounds: &[Hsla], ratio: f32) -> Hsla {
    let enough = |color: Hsla| {
        backgrounds
            .iter()
            .all(|background| contrast_ratio(color, *background) >= ratio)
    };
    let opaque = Hsla { a: 1., ..color };
    if enough(opaque) {
        return color;
    }
    // Away from the first background's lightness.
    let darker = backgrounds
        .first()
        .is_some_and(|background| background.l >= 0.5);
    let mut adjusted = opaque;
    for _ in 0..100 {
        adjusted.l = if darker {
            (adjusted.l - 0.01).max(0.)
        } else {
            (adjusted.l + 0.01).min(1.)
        };
        if enough(adjusted) {
            break;
        }
    }
    adjusted
}

/// Adjusts the theme's colors that fall short of WCAG 2.2 AA contrast: 4.5:1
/// for text and 3:1 for the edges of inputs and the focus ring.
pub fn apply_accessible_colors(cx: &mut App) {
    use gpui_kit::component::Theme;
    let theme = Theme::global(cx);
    let background = Hsla {
        a: 1.,
        ..theme.background
    };
    let secondary = Hsla {
        a: 1.,
        ..theme.secondary
    };
    let sidebar = Hsla {
        a: 1.,
        ..theme.sidebar
    };
    let muted_foreground = with_contrast(
        theme.muted_foreground,
        &[background, secondary, sidebar],
        4.5,
    );
    let danger = with_contrast(theme.danger, &[background], 4.5);
    let danger_foreground = with_contrast(theme.danger_foreground, &[danger], 4.5);
    let warning = with_contrast(theme.warning, &[background], 4.5);
    let input = with_contrast(theme.input, &[background], 3.);
    let ring = with_contrast(theme.ring, &[background], 3.);
    let changed = [
        (theme.muted_foreground, muted_foreground),
        (theme.danger, danger),
        (theme.danger_foreground, danger_foreground),
        (theme.warning, warning),
        (theme.input, input),
        (theme.ring, ring),
    ]
    .iter()
    .any(|(before, after)| before != after);
    // Only when something changes, since changing the theme notifies those
    // who observe it, this function included.
    if changed {
        let theme = Theme::global_mut(cx);
        theme.muted_foreground = muted_foreground;
        theme.danger = danger;
        theme.button_danger = danger;
        theme.danger_foreground = danger_foreground;
        theme.button_danger_foreground = danger_foreground;
        theme.warning = warning;
        theme.input = input;
        theme.ring = ring;
    }
}

/// Keeps the theme's colors accessible when the system's appearance or the
/// theme changes.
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
        let theme = Theme::global(cx);
        // Only when something changes, since changing the theme notifies
        // those who observe it, this function included.
        if theme.font_family != BUNDLED_SANS || theme.mono_font_family != BUNDLED_MONO {
            let theme = Theme::global_mut(cx);
            theme.font_family = BUNDLED_SANS.into();
            theme.mono_font_family = BUNDLED_MONO.into();
        }
    }
    apply(cx);
    cx.observe_global::<gpui_kit::component::Theme>(apply)
        .detach();
}

pub fn keep_accessible_colors(cx: &mut App) {
    apply_accessible_colors(cx);
    cx.observe_global::<gpui_kit::component::Theme>(apply_accessible_colors)
        .detach();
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
    keep_accessible_colors(cx);
    #[cfg(target_arch = "wasm32")]
    keep_bundled_fonts(cx);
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
        desktop::apply_language(&platform);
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
