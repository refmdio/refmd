//! Protected surfaces, pinned fallback fonts, accessible dialog/alert chrome,
//! and contrast-safe buttons (themes section 8).

use gpui_kit::component::Theme;
use gpui_kit::*;

use super::{Chain, PartName, TEXT, Themed as _, chain};
use crate::shared::appearance::Appearance;

/// The colors of protected surfaces (themes section 8): the theme's own,
/// raised to the minimum contrast, whatever the theme and the user's
/// settings. Protected surfaces set these themselves, so that a theme stays
/// free everywhere else.
pub fn safe_colors(cx: &App) -> gpui_kit::component::ThemeColor {
    crate::shared::contrast::adjusted(&Theme::global(cx).colors, true).0
}

/// A container for a protected surface: a security warning, a code to
/// compare, a permission prompt, or a confirmation. It draws its own
/// background, text, and border in [`safe_colors`], over whatever is behind
/// it, and takes no rules of the theme; content inside it that sets its own
/// colors should take them from [`safe_colors`] too, and buttons from
/// [`safe_button`].
pub fn protected_surface(overlay: bool, cx: &App) -> Div {
    let colors = safe_colors(cx);
    let (background, foreground) = if overlay {
        (colors.popover, colors.popover_foreground)
    } else {
        (colors.background, colors.foreground)
    };
    div()
        .bg(Hsla {
            a: 1.,
            ..background
        })
        .text_color(foreground)
        .border_color(colors.border)
        .pinned_sans()
}

/// Whether a protected surface with controls is shown: a protected dialog,
/// page, or confirmation, or the sign-in screen.
#[derive(Default)]
pub struct ProtectedShown {
    active: bool,
    mutated: bool,
}

impl Global for ProtectedShown {}

impl ProtectedShown {
    pub fn active(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|shown| shown.active)
    }
}

/// Whether `contrast::guard` with `all = true` applies any non-permanent
/// contrast overrides beyond [`crate::shared::contrast::PROTECTED_TOKENS`].
fn needs_theme_override(cx: &App) -> bool {
    if Appearance::own_theme_in_use(cx) || Appearance::enforce_contrast(cx) {
        return false;
    }
    crate::shared::contrast::adjusted(&Theme::global(cx).colors, true)
        .1
        .iter()
        .any(|adj| {
            adj.applied() && !crate::shared::contrast::PROTECTED_TOKENS.contains(&adj.token())
        })
}

/// Notes that a protected surface with controls is shown. GPUI Kit's
/// inputs, checkboxes, and switches draw their fields and indicators from
/// the theme, with no colors of their own to set, so while such a surface is
/// shown the theme's colors are raised to the minimum contrast everywhere
/// (themes section 8); [`release_protected_controls`] restores them.
pub fn protect_controls(cx: &mut App) {
    if ProtectedShown::active(cx) {
        return;
    }
    let mutated = needs_theme_override(cx);
    cx.set_global(ProtectedShown {
        active: true,
        mutated,
    });
    if mutated {
        cx.defer(crate::shared::contrast::guard);
    }
}

/// Restores the theme's colors once no protected dialog is open:
/// called when the workbench is drawn, after sign-in and after an overlay
/// closes.
pub fn release_protected_controls(window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    if !ProtectedShown::active(cx) || window.has_active_dialog(cx) {
        return;
    }
    release(cx);
}

/// Restores the theme's colors when a protected page of an overlay that
/// stays open, such as the account page of the settings, gives way to
/// another page.
pub fn release_protected_page(cx: &mut App) {
    if ProtectedShown::active(cx) {
        release(cx);
    }
}

/// Restores the theme's colors when protection actually overrode them.
pub(super) fn release(cx: &mut App) {
    let was_mutated = cx
        .try_global::<ProtectedShown>()
        .is_some_and(|shown| shown.mutated);
    let mid_session_mutated = !(Appearance::own_theme_in_use(cx)
        || Appearance::enforce_contrast(cx))
        && crate::shared::contrast::ContrastReport::adjustments(cx)
            .iter()
            .any(|adj| {
                adj.applied() && !crate::shared::contrast::PROTECTED_TOKENS.contains(&adj.token())
            });
    cx.set_global(ProtectedShown::default());
    if was_mutated || mid_session_mutated {
        cx.defer(|cx| Appearance::apply(None, cx));
    }
}

/// The faces protected surfaces are drawn with, from the client's binary,
/// whatever the theme names (themes section 8). Theme fonts cannot take
/// their names (`shared::theme_fonts`).
pub const PINNED_SANS: &str = "IBM Plex Sans";

/// The faces that draw what the interface's faces lack, such as Japanese,
/// in the order tried: each platform's sans-serif faces for Japanese, then
/// for Chinese and Korean. Without them, a weight a platform's sans-serif CJK
/// face lacks, such as the semibold of headings, falls back to whichever
/// face has it, which may be a serif one. Faces a machine lacks are skipped.
const INTERFACE_FALLBACKS: &[&str] = &[
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "Source Han Sans JP",
    "Hiragino Sans",
    "Hiragino Kaku Gothic ProN",
    "Yu Gothic UI",
    "Meiryo UI",
    "Noto Sans CJK SC",
    "PingFang SC",
    "Microsoft YaHei UI",
    "Noto Sans CJK KR",
    "Apple SD Gothic Neo",
    "Malgun Gothic",
];

/// [`INTERFACE_FALLBACKS`] as GPUI takes them.
pub fn interface_fallbacks() -> FontFallbacks {
    FontFallbacks::from_fonts(
        INTERFACE_FALLBACKS
            .iter()
            .map(|face| (*face).to_owned())
            .collect(),
    )
}

/// Draws an element's text in the pinned sans face, with its fallbacks.
pub trait PinnedSans: Styled + Sized {
    fn pinned_sans(mut self) -> Self {
        let text = self.text_style();
        text.font_family = Some(PINNED_SANS.into());
        text.font_fallbacks = Some(interface_fallbacks());
        self
    }
}

impl<E: Styled> PinnedSans for E {}

/// Gives every window's text [`INTERFACE_FALLBACKS`]: the window's root
/// surface holds the views and their overlays, which inherit its text style.
struct TextFallbacks;

impl Render for TextFallbacks {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl gpui_kit::base::RootPlugin for TextFallbacks {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, _: &mut App) {
        surface.text_style().font_fallbacks = Some(interface_fallbacks());
    }
}

/// Registers [`TextFallbacks`] for the windows opened afterwards.
pub fn register_text_fallbacks(cx: &mut App) {
    gpui_kit::base::Root::register_plugin::<TextFallbacks>(cx, |_, _| TextFallbacks);
}
pub const PINNED_MONO: &str = "IBM Plex Mono";

/// Adds the pinned faces to the text system. The web client adds them when
/// it starts (`bin/web.rs`).
#[cfg(not(target_arch = "wasm32"))]
pub fn add_pinned_faces(cx: &mut App) {
    let _ = cx.text_system().add_fonts(vec![
        std::borrow::Cow::Borrowed(crate::LATIN_FONT),
        std::borrow::Cow::Borrowed(crate::LATIN_SEMIBOLD_FONT),
        std::borrow::Cow::Borrowed(crate::MONO_FONT),
    ]);
}

/// The tone of text on a protected surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeTone {
    Normal,
    Muted,
    Danger,
}

/// Text for a protected surface, in [`safe_colors`] and the pinned face:
/// for the titles, descriptions, and codes of protected dialogs, whose own
/// text would take the theme's colors.
pub fn safe_text(
    text: impl Into<SharedString>,
    tone: SafeTone,
    cx: &App,
) -> gpui_kit::component::label::Label {
    let colors = safe_colors(cx);
    let color = match tone {
        SafeTone::Normal => colors.popover_foreground,
        SafeTone::Muted => colors.muted_foreground,
        SafeTone::Danger => colors.danger,
    };
    gpui_kit::component::label::Label::new(text)
        .text_color(color)
        .pinned_sans()
}

/// A code to compare or copy on a protected surface, in the pinned
/// monospace face.
pub fn safe_code(text: impl Into<SharedString>, cx: &App) -> gpui_kit::component::label::Label {
    gpui_kit::component::label::Label::new(text)
        .text_color(safe_colors(cx).popover_foreground)
        .font_family(PINNED_MONO)
}

type Dialog = gpui_kit::component::dialog::Dialog;
type AlertDialog = gpui_kit::component::dialog::AlertDialog;

/// Wraps the builder of a dialog so that the dialog takes the theme's rules
/// for `dialog` (themes section 4.3): `window.open_dialog(cx,
/// dialog_part(move |dialog, window, cx| …))`.
pub fn dialog_part<F>(build: F) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| build(dialog, window, cx).themed(&chain(&["window", "dialog"]), cx)
}

/// Wraps the builder of a dialog the same way, then hands the themed
/// dialog to `finish`, which may read what the theme set, such as its
/// padding.
pub fn dialog_part_then<F, G>(
    build: F,
    finish: G,
) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
    G: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| {
        let dialog = build(dialog, window, cx).themed(&chain(&["window", "dialog"]), cx);
        finish(dialog, window, cx)
    }
}

/// Wraps the builder of a confirmation the same way.
pub fn alert_part<F>(
    build: F,
) -> impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static
where
    F: Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
{
    move |alert, window, cx| build(alert, window, cx).themed(&chain(&["window", "dialog"]), cx)
}

/// Opens a dialog titled `title` holding one view, such as the
/// notifications: the same frame as the dialogs of pages, without their
/// list. The dialog is named by its title and takes focus.
pub fn open_panel_dialog(title: SharedString, content: AnyView, window: &mut Window, cx: &mut App) {
    open_panel_dialog_sized(title, content, 36., window, cx);
}

/// Opens a wider panel dialog for views such as document history diffs that
/// benefit from extra horizontal room on desktop viewports while collapsing
/// cleanly on narrow screens.
pub fn open_wide_panel_dialog(
    title: SharedString,
    content: AnyView,
    window: &mut Window,
    cx: &mut App,
) {
    open_panel_dialog_sized(title, content, 46., window, cx);
}

fn open_panel_dialog_sized(
    title: SharedString,
    content: AnyView,
    width_em: f32,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::WindowExt as _;
    let width = Theme::global(cx).font_size * width_em;
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let viewport = window.viewport_size();
            let narrow = viewport.width < px(640.);
            let width = if narrow {
                (viewport.width - px(16.)).max(px(280.))
            } else {
                width.min(viewport.width - px(48.))
            };
            let height = if narrow {
                (viewport.height - px(104.)).clamp(px(240.), px(720.))
            } else {
                (viewport.height - px(200.)).clamp(px(240.), px(640.))
            };
            dialog.title(title.clone()).w(width).centered().child(
                div()
                    .id("panel-dialog")
                    .max_h(height)
                    .overflow_y_scroll()
                    .child(content.clone()),
            )
        }),
    );
}

/// The chain of a protected dialog: it takes no rule that could hide, move,
/// or fade it (themes section 8).
fn protected_dialog_chain() -> Chain {
    vec![PartName::new("window"), PartName::new("dialog").protected()]
}

/// Wraps the builder of a protected confirmation (themes section 8): it is
/// drawn in [`safe_colors`] and the pinned face, its buttons too, and takes
/// no rule that could hide, move, or fade it. Its title and description
/// should be [`safe_text`]. With `danger`, its OK button is the danger one.
pub fn protected_alert<F>(
    danger: bool,
    build: F,
) -> impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static
where
    F: Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
{
    move |alert, window, cx| {
        let colors = safe_colors(cx);
        let (ok, cancel) = safe_variants(danger, cx);
        protect_controls(cx);
        build(alert, window, cx)
            .themed(&protected_dialog_chain(), cx)
            .bg(Hsla {
                a: 1.,
                ..colors.popover
            })
            .text_color(colors.popover_foreground)
            .pinned_sans()
            .ok_variant(ok)
            .cancel_variant(cancel)
    }
}

/// Wraps the builder of a protected dialog: drawn in [`safe_colors`] and
/// the pinned face, taking no rule that could hide, move, or fade it. Its
/// content should be a [`protected_surface`] and its buttons [`safe_button`].
pub fn protected_dialog<F>(build: F) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| {
        let colors = safe_colors(cx);
        protect_controls(cx);
        build(dialog, window, cx)
            .themed(&protected_dialog_chain(), cx)
            .bg(Hsla {
                a: 1.,
                ..colors.popover
            })
            .text_color(colors.popover_foreground)
            .pinned_sans()
    }
}

/// The OK and Cancel button variants of a protected confirmation.
fn safe_variants(
    danger: bool,
    cx: &App,
) -> (
    gpui_kit::component::button::ButtonVariant,
    gpui_kit::component::button::ButtonVariant,
) {
    let ok = if danger {
        SafeButton::Danger
    } else {
        SafeButton::Primary
    };
    (
        safe_variant(ok, cx),
        safe_variant(SafeButton::Secondary, cx),
    )
}

/// The variant a protected surface's button of `kind` is drawn in: for the
/// primary and the danger buttons, the theme's own, solid as everywhere
/// else, where its text is legible on its fills over the window and over
/// overlays; otherwise, and for the secondary button, tints of
/// [`safe_button_colors`], which always are.
fn safe_variant(kind: SafeButton, cx: &App) -> gpui_kit::component::button::ButtonVariant {
    use gpui_kit::component::button::ButtonVariant;
    let own = match kind {
        SafeButton::Primary => Some(ButtonVariant::Primary),
        SafeButton::Danger => Some(ButtonVariant::Danger),
        SafeButton::Secondary => None,
    };
    match own {
        Some(variant) if theme_button_legible(kind, cx) => variant,
        _ => ButtonVariant::Custom(safe_button_colors(kind, cx).variant(cx)),
    }
}

/// The text and fills, at rest, hovered, and pressed, of the theme's own
/// button of `kind`, for the primary and the danger buttons.
fn theme_button(kind: SafeButton, cx: &App) -> Option<(Hsla, [Hsla; 3])> {
    let colors = &Theme::global(cx).colors;
    match kind {
        SafeButton::Primary => Some((
            colors.button_primary_foreground,
            [
                colors.button_primary,
                colors.button_primary_hover,
                colors.button_primary_active,
            ],
        )),
        SafeButton::Danger => Some((
            colors.button_danger_foreground,
            [
                colors.button_danger,
                colors.button_danger_hover,
                colors.button_danger_active,
            ],
        )),
        SafeButton::Secondary => None,
    }
}

/// Whether the theme's own button of `kind` is legible in every state, over
/// the window and over overlays.
fn theme_button_legible(kind: SafeButton, cx: &App) -> bool {
    use crate::shared::contrast::{contrast_ratio, over};
    let Some((text, fills)) = theme_button(kind, cx) else {
        return false;
    };
    let colors = &Theme::global(cx).colors;
    [colors.background, colors.popover]
        .into_iter()
        .all(|surface| {
            fills.iter().all(|fill| {
                let seen = over(*fill, surface);
                contrast_ratio(over(text, seen), seen) >= TEXT
            })
        })
}

/// How a protected surface's button of `kind` is painted, as its text and
/// its fills at rest, hovered, and pressed, which may be translucent over
/// what is behind the button.
#[cfg(test)]
pub fn safe_button_look(kind: SafeButton, cx: &App) -> (Hsla, [Hsla; 3]) {
    if theme_button_legible(kind, cx)
        && let Some(look) = theme_button(kind, cx)
    {
        return look;
    }
    let safe = safe_button_colors(kind, cx);
    (
        safe.text,
        [safe.color.opacity(0.2), safe.hover, safe.active],
    )
}

/// What a button of a protected surface does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeButton {
    Primary,
    Danger,
    Secondary,
}

/// The colors of a button on a protected surface. GPUI Kit paints a custom
/// button at rest in its color at 20%, and hovered and pressed in the fills
/// given, translucent here at 30% and 40% of the same color, so all three
/// are tints of the button's color over what is behind it; the text is
/// legible on each, over the window and over overlays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeButtonColors {
    pub color: Hsla,
    pub text: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
}

impl SafeButtonColors {
    fn variant(self, cx: &App) -> gpui_kit::component::button::ButtonCustomVariant {
        gpui_kit::component::button::ButtonCustomVariant::new(cx)
            .color(self.color)
            .foreground(self.text)
            .hover(self.hover)
            .active(self.active)
    }
}

/// The colors of a protected surface's button of `kind`, from
/// [`safe_colors`].
pub fn safe_button_colors(kind: SafeButton, cx: &App) -> SafeButtonColors {
    use crate::shared::contrast::{over, with_contrast};
    let colors = safe_colors(cx);
    let (color, text) = match kind {
        SafeButton::Primary => (colors.primary, colors.primary),
        SafeButton::Danger => (colors.danger, colors.danger),
        SafeButton::Secondary => (colors.secondary, colors.secondary_foreground),
    };
    let color = Hsla { a: 1., ..color };
    let fills: Vec<Hsla> = [colors.background, colors.popover]
        .into_iter()
        .flat_map(|surface| [0.2, 0.3, 0.4].map(|opacity| over(color.opacity(opacity), surface)))
        .collect();
    SafeButtonColors {
        color,
        text: with_contrast(Hsla { a: 1., ..text }, &fills, TEXT),
        hover: color.opacity(0.3),
        active: color.opacity(0.4),
    }
}

/// A button for a protected surface, legible whatever the theme
/// ([`safe_variant`]).
pub fn safe_button(
    button: gpui_kit::component::button::Button,
    kind: SafeButton,
    cx: &App,
) -> gpui_kit::component::button::Button {
    use gpui_kit::component::button::ButtonVariants as _;
    button.with_variant(safe_variant(kind, cx))
}
