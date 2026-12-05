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
pub fn keep_accessible_colors(cx: &mut App) {
    apply_accessible_colors(cx);
    cx.observe_global::<gpui_kit::component::Theme>(apply_accessible_colors)
        .detach();
}

/// The smallest window in which every screen keeps its primary task.
pub fn minimum_window_size() -> Size<Pixels> {
    size(px(720.), px(480.))
}

/// Initializes GPUI Kit and opens the application window.
pub fn open(cx: &mut App) {
    init(cx);
    keep_accessible_colors(cx);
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
