//! Keeps every theme accessible (requirement 2.5, themes section 8): after a
//! theme's tokens are applied, text must reach 4.5:1 against the backgrounds
//! it is drawn on, and the edges of inputs and the focus ring 3:1 against
//! the window's background. Colors that fall short are made lighter or
//! darker, keeping their hue, and every adjustment is recorded so that a
//! theme's details can list it.

use gpui_kit::component::{Theme, ThemeColor};
use gpui_kit::*;

/// Text and its backgrounds.
const TEXT: f32 = 4.5;
/// Edges of controls and focus indicators.
const EDGE: f32 = 3.;

/// One color the guard changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Adjustment {
    token: &'static str,
    before: Hsla,
    after: Hsla,
    ratio: f32,
    applied: bool,
}

impl Adjustment {
    /// The token's name in the theme format, such as `muted.foreground`.
    pub fn token(&self) -> &'static str {
        self.token
    }

    /// The theme's color.
    #[cfg(test)]
    pub fn before(&self) -> Hsla {
        self.before
    }

    /// The color used instead.
    pub fn after(&self) -> Hsla {
        self.after
    }

    /// The contrast ratio the color falls short of, or was raised to.
    pub fn ratio(&self) -> f32 {
        self.ratio
    }

    /// Whether the color was raised; otherwise the shortfall is only
    /// reported.
    pub fn applied(&self) -> bool {
        self.applied
    }
}

/// The adjustments made to the theme in use.
#[derive(Default)]
pub struct ContrastReport {
    adjustments: Vec<Adjustment>,
}

impl Global for ContrastReport {}

impl ContrastReport {
    /// The adjustments made to the theme in use, if any.
    pub fn adjustments(cx: &App) -> &[Adjustment] {
        cx.try_global::<Self>()
            .map(|report| report.adjustments.as_slice())
            .unwrap_or_default()
    }

    /// Forgets the adjustments, before another theme is applied.
    pub fn clear(cx: &mut App) {
        cx.set_global(Self::default());
    }

    /// Records what the colors of highlighted code fall short by, in place
    /// of what they fell short by before, without notifying observers when
    /// nothing changed.
    pub fn set_code(adjustments: Vec<Adjustment>, cx: &mut App) {
        let is_code = |adjustment: &Adjustment| adjustment.token.starts_with("syntax.");
        let current: Vec<&Adjustment> = Self::adjustments(cx)
            .iter()
            .filter(|adjustment| is_code(adjustment))
            .collect();
        if current.len() == adjustments.len()
            && current
                .iter()
                .zip(&adjustments)
                .all(|(a, b)| a.token == b.token && a.after == b.after && a.applied == b.applied)
        {
            return;
        }
        let report = cx.default_global::<Self>();
        report.adjustments.retain(|adjustment| !is_code(adjustment));
        report.adjustments.extend(adjustments);
    }
}

/// Measures the color of a kind of highlighted code, by its token, such as
/// `syntax.keyword`, against the backgrounds code is drawn on: what it falls
/// short of 4.5:1 by, raised there with `apply`.
pub fn code_adjustment(
    token: &'static str,
    color: Hsla,
    backgrounds: &[Hsla],
    apply: bool,
) -> Option<Adjustment> {
    let after = with_contrast(color, backgrounds, TEXT);
    (after != color).then_some(Adjustment {
        token,
        before: color,
        after,
        ratio: TEXT,
        applied: apply,
    })
}

/// A fill a color is drawn on, composited over the window's background.
#[derive(Clone, Copy)]
enum Fill {
    /// A token's color as it is.
    Token(fn(&ThemeColor) -> Hsla),
    /// A token's color at an opacity, as GPUI Kit's soft fills.
    Tinted(fn(&ThemeColor) -> Hsla, f32),
    /// The color itself at an opacity, as the fill of an outline button
    /// whose text is that color.
    Own(f32),
}

/// A rule of the guard: the token drawn on the given fills, at least
/// `ratio`.
struct Rule {
    token: &'static str,
    color: fn(&ThemeColor) -> Hsla,
    set: fn(&mut ThemeColor, Hsla),
    fills: Vec<Fill>,
    ratio: f32,
}

impl Rule {
    /// The opaque backgrounds the rule's color is drawn on, when it is
    /// `own`.
    fn backgrounds(&self, colors: &ThemeColor, own: Hsla) -> Vec<Hsla> {
        let base = colors.background;
        self.fills
            .iter()
            .map(|fill| {
                let fill = match *fill {
                    Fill::Token(color) => color(colors),
                    Fill::Tinted(color, opacity) => color(colors).opacity(opacity),
                    Fill::Own(opacity) => own.opacity(opacity),
                };
                over(fill, base)
            })
            .collect()
    }
}

macro_rules! fill {
    ($field:ident) => {
        Fill::Token(|colors| colors.$field)
    };
    ($field:ident, $opacity:expr) => {
        Fill::Tinted(|colors| colors.$field, $opacity)
    };
}

macro_rules! rule {
    ($token:literal, $field:ident, [$($fill:expr),+ $(,)?], $ratio:expr) => {
        Rule {
            token: $token,
            color: |colors| colors.$field,
            set: |colors, color| colors.$field = color,
            fills: vec![$($fill),+],
            ratio: $ratio,
        }
    };
}

/// The pairs the interface draws, with the fills GPUI Kit 1.0 paints them
/// on (gpui-component's `button.rs`): solid buttons on their `button.*`
/// fills, normal, hovered, and pressed; outline buttons' text, which is the
/// role's color, on that color at 10%, 20%, and 40%; ghost buttons on the
/// window, the accent, and the pressed fill. The order matters: a fill
/// adjusted by an earlier rule is what later rules measure against.
fn rules() -> Vec<Rule> {
    vec![
        // Edges, measured against the window: the default outline button's
        // fills are tinted with the input's edge.
        rule!("caret", caret, [fill!(background)], EDGE),
        rule!("input.border", input, [fill!(background)], EDGE),
        rule!("ring", ring, [fill!(background)], EDGE),
        rule!(
            "foreground",
            foreground,
            [
                fill!(background),
                fill!(secondary),
                fill!(sidebar),
                fill!(popover)
            ],
            TEXT
        ),
        rule!(
            "muted.foreground",
            muted_foreground,
            [
                fill!(background),
                fill!(secondary),
                fill!(sidebar),
                fill!(popover)
            ],
            TEXT
        ),
        rule!(
            "sidebar.foreground",
            sidebar_foreground,
            [fill!(sidebar)],
            TEXT
        ),
        rule!(
            "sidebar.accent.foreground",
            sidebar_accent_foreground,
            [fill!(sidebar_accent)],
            TEXT
        ),
        rule!(
            "sidebar.primary.foreground",
            sidebar_primary_foreground,
            [fill!(sidebar_primary)],
            TEXT
        ),
        rule!(
            "popover.foreground",
            popover_foreground,
            [fill!(popover)],
            TEXT
        ),
        rule!(
            "primary.background",
            primary,
            [
                fill!(background),
                Fill::Own(0.1),
                fill!(primary_hover, 0.2),
                fill!(primary_active, 0.4)
            ],
            TEXT
        ),
        rule!(
            "primary.foreground",
            primary_foreground,
            [fill!(primary)],
            TEXT
        ),
        rule!(
            "secondary.foreground",
            secondary_foreground,
            [
                fill!(secondary),
                fill!(background),
                fill!(sidebar),
                fill!(popover),
                fill!(button_active),
                fill!(secondary, 0.1),
                fill!(secondary_hover, 0.2),
                fill!(secondary_active, 0.4)
            ],
            TEXT
        ),
        rule!(
            "accent.foreground",
            accent_foreground,
            [fill!(accent), fill!(accent, 0.5)],
            TEXT
        ),
        rule!(
            "button.foreground",
            button_foreground,
            [
                fill!(button),
                fill!(button_hover),
                fill!(button_active),
                fill!(background),
                fill!(input, 0.3),
                fill!(input, 0.5),
                fill!(input, 0.7)
            ],
            TEXT
        ),
        rule!(
            "button.primary.foreground",
            button_primary_foreground,
            [
                fill!(button_primary),
                fill!(button_primary_hover),
                fill!(button_primary_active)
            ],
            TEXT
        ),
        rule!(
            "button.secondary.foreground",
            button_secondary_foreground,
            [
                fill!(button_secondary),
                fill!(button_secondary_hover),
                fill!(button_secondary_active)
            ],
            TEXT
        ),
        rule!(
            "button.danger.foreground",
            button_danger_foreground,
            [
                fill!(button_danger),
                fill!(button_danger_hover),
                fill!(button_danger_active)
            ],
            TEXT
        ),
        rule!(
            "button.warning.foreground",
            button_warning_foreground,
            [
                fill!(button_warning),
                fill!(button_warning_hover),
                fill!(button_warning_active)
            ],
            TEXT
        ),
        rule!(
            "button.success.foreground",
            button_success_foreground,
            [
                fill!(button_success),
                fill!(button_success_hover),
                fill!(button_success_active)
            ],
            TEXT
        ),
        rule!(
            "button.info.foreground",
            button_info_foreground,
            [
                fill!(button_info),
                fill!(button_info_hover),
                fill!(button_info_active)
            ],
            TEXT
        ),
        rule!("tab.foreground", tab_foreground, [fill!(tab_bar)], TEXT),
        rule!(
            "tab.active.foreground",
            tab_active_foreground,
            [fill!(tab_active)],
            TEXT
        ),
        rule!(
            "table.head.foreground",
            table_head_foreground,
            [fill!(table_head)],
            TEXT
        ),
        rule!("link", link, [fill!(background)], TEXT),
        rule!("link.hover", link_hover, [fill!(background)], TEXT),
        rule!("link.active", link_active, [fill!(background)], TEXT),
        rule!(
            "danger.background",
            danger,
            [
                fill!(background),
                Fill::Own(0.1),
                fill!(danger_hover, 0.2),
                fill!(danger_active, 0.4)
            ],
            TEXT
        ),
        rule!(
            "danger.foreground",
            danger_foreground,
            [fill!(danger)],
            TEXT
        ),
        rule!(
            "warning.background",
            warning,
            [
                fill!(background),
                Fill::Own(0.1),
                fill!(warning_hover, 0.2),
                fill!(warning_active, 0.4)
            ],
            TEXT
        ),
        rule!(
            "warning.foreground",
            warning_foreground,
            [fill!(warning)],
            TEXT
        ),
        rule!(
            "success.background",
            success,
            [
                fill!(background),
                Fill::Own(0.1),
                fill!(success_hover, 0.2),
                fill!(success_active, 0.4)
            ],
            TEXT
        ),
        rule!(
            "success.foreground",
            success_foreground,
            [fill!(success)],
            TEXT
        ),
        rule!(
            "info.background",
            info,
            [
                fill!(background),
                Fill::Own(0.1),
                fill!(info_hover, 0.2),
                fill!(info_active, 0.4)
            ],
            TEXT
        ),
        rule!("info.foreground", info_foreground, [fill!(info)], TEXT),
    ]
}

/// `color` drawn over `base`: the opaque color the eye sees.
pub fn over(color: Hsla, base: Hsla) -> Hsla {
    let base = Hsla { a: 1., ..base };
    if color.a >= 1. {
        color
    } else {
        base.blend(color)
    }
}

/// The contrast ratio of two opaque colors (WCAG 2.2).
pub fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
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
/// `backgrounds`, keeping its hue. Of the two directions, the one that needs
/// the smaller change wins; if neither reaches the ratio, the color goes as
/// far as it can from the first background.
pub fn with_contrast(color: Hsla, backgrounds: &[Hsla], ratio: f32) -> Hsla {
    with_contrast_on(color, |_| backgrounds.to_vec(), ratio)
}

/// As [`with_contrast`], against backgrounds that depend on the color, as
/// fills tinted with it do.
fn with_contrast_on(color: Hsla, backgrounds: impl Fn(Hsla) -> Vec<Hsla>, ratio: f32) -> Hsla {
    let enough = |color: Hsla| {
        backgrounds(color)
            .iter()
            .all(|background| contrast_ratio(color, *background) >= ratio)
    };
    let opaque = Hsla { a: 1., ..color };
    if enough(opaque) {
        return color;
    }
    let step = |lighter: bool| {
        let mut adjusted = opaque;
        for _ in 0..100 {
            adjusted.l = if lighter {
                (adjusted.l + 0.01).min(1.)
            } else {
                (adjusted.l - 0.01).max(0.)
            };
            if enough(adjusted) {
                return Some(adjusted);
            }
        }
        None
    };
    let darker = step(false);
    let lighter = step(true);
    match (darker, lighter) {
        (Some(darker), Some(lighter)) => {
            if (opaque.l - darker.l) <= (lighter.l - opaque.l) {
                darker
            } else {
                lighter
            }
        }
        (Some(darker), None) => darker,
        (None, Some(lighter)) => lighter,
        (None, None) => {
            // Away from the first background's lightness, as far as possible.
            let away_from_light = backgrounds(opaque)
                .first()
                .is_some_and(|background| background.l >= 0.5);
            Hsla {
                l: if away_from_light { 0. } else { 1. },
                ..opaque
            }
        }
    }
}

/// The tokens kept at the minimum contrast in every theme (themes section
/// 8): the focus ring, which GPUI Kit's controls draw from the theme, also
/// on protected surfaces, where everything else draws its own colors
/// (`shared::theme_parts::safe_colors`).
pub const PROTECTED_TOKENS: [&str; 1] = ["ring"];

/// The colors of `colors` adjusted to the rules, with the adjustments. With
/// `all`, every color that falls short is raised; otherwise only those of
/// [`PROTECTED_TOKENS`], and the others are reported.
pub fn adjusted(colors: &ThemeColor, all: bool) -> (ThemeColor, Vec<Adjustment>) {
    let mut colors = *colors;
    let mut adjustments = Vec::new();
    for rule in rules() {
        let before = (rule.color)(&colors);
        let after = with_contrast_on(before, |own| rule.backgrounds(&colors, own), rule.ratio);
        if after != before {
            let applied = all || PROTECTED_TOKENS.contains(&rule.token);
            if applied {
                (rule.set)(&mut colors, after);
            }
            adjustments.push(Adjustment {
                token: rule.token,
                before,
                after,
                ratio: rule.ratio,
                applied,
            });
        }
    }
    (colors, adjustments)
}

/// Adjusts the theme in use and records the adjustments. Records nothing
/// when nothing changes, so that the guard, which observes the theme, does
/// not erase the record of the change it made itself.
pub fn guard(cx: &mut App) {
    // RefMD's own themes are kept conforming (requirement 2.5); others, the
    // ones GPUI Kit publishes and installed ones, are used as they are given,
    // apart from the protected tokens, unless the user asks for the minimum
    // contrast everywhere.
    let all = crate::shared::appearance::Appearance::own_theme_in_use(cx)
        || crate::shared::appearance::Appearance::enforce_contrast(cx)
        || crate::shared::theme_parts::ProtectedShown::active(cx);
    let (colors, adjustments) = adjusted(&Theme::global(cx).colors, all);
    if adjustments.is_empty() {
        return;
    }
    if adjustments.iter().any(|adjustment| adjustment.applied) {
        // Through `update`, so that the tokens GPUI Kit paints fills and
        // text from follow the adjusted colors.
        Theme::update(cx, |theme| theme.colors = colors);
    }
    let report = cx.default_global::<ContrastReport>();
    for adjustment in adjustments {
        report
            .adjustments
            .retain(|known| known.token != adjustment.token);
        report.adjustments.push(adjustment);
    }
}

/// Keeps the theme accessible whenever it changes.
pub fn keep(cx: &mut App) {
    guard(cx);
    cx.observe_global::<Theme>(guard).detach();
}

#[cfg(test)]
mod tests {
    use super::{TEXT, adjusted, contrast_ratio, over};
    use gpui_kit::Hsla;
    use gpui_kit::component::ThemeColor;

    fn hsla(h: f32, s: f32, l: f32) -> Hsla {
        Hsla { h, s, l, a: 1. }
    }

    #[test]
    fn colors_that_fall_short_reach_the_ratio_and_are_recorded() {
        let mut colors = ThemeColor::default();
        colors.background = hsla(0., 0., 1.);
        colors.foreground = hsla(0., 0., 0.1);
        colors.muted_foreground = hsla(0., 0., 0.8);
        colors.secondary = hsla(0., 0., 0.96);
        colors.sidebar = hsla(0., 0., 0.98);
        colors.popover = hsla(0., 0., 1.);
        let (adjusted, adjustments) = adjusted(&colors, true);
        assert!(contrast_ratio(adjusted.muted_foreground, colors.background) >= TEXT);
        assert!(
            adjustments
                .iter()
                .any(|adjustment| adjustment.token() == "muted.foreground")
        );
        // A color that passes is left alone.
        assert_eq!(adjusted.foreground, colors.foreground);
        assert!(
            !adjustments
                .iter()
                .any(|adjustment| adjustment.token() == "foreground")
        );
        // Adjusted again, nothing changes.
        assert!(super::adjusted(&adjusted, true).1.is_empty());
    }

    #[test]
    fn translucent_backgrounds_are_measured_over_the_window() {
        let base = hsla(0., 0., 1.);
        let tint = Hsla {
            a: 0.1,
            ..hsla(0., 0., 0.)
        };
        let seen = over(tint, base);
        assert!(seen.l < 1. && seen.l > 0.8);
    }

    #[test]
    fn button_fills_stay_and_their_text_is_measured_on_them() {
        let mut colors = ThemeColor::default();
        colors.background = hsla(0., 0., 0.04);
        colors.danger = hsla(0., 0.9, 0.71);
        // Soft fills, as GPUI Kit's dark theme has them, and text that is
        // legible only on the solid color.
        colors.button_danger = colors.danger.opacity(0.2);
        colors.button_danger_hover = colors.danger.opacity(0.3);
        colors.button_danger_active = colors.danger.opacity(0.4);
        colors.button_danger_foreground = hsla(0., 0.7, 0.24);
        colors.danger_hover = colors.danger;
        colors.danger_active = colors.danger;
        let (adjusted, _) = adjusted(&colors, true);
        assert_eq!(adjusted.button_danger, colors.button_danger);
        for fill in [
            colors.button_danger,
            colors.button_danger_hover,
            colors.button_danger_active,
        ] {
            let seen = over(fill, colors.background);
            assert!(contrast_ratio(adjusted.button_danger_foreground, seen) >= TEXT);
        }
        // Outline buttons' text, the role's color, on its own tint at rest
        // and on the pressed color's.
        for fill in [
            adjusted.danger.opacity(0.1),
            colors.danger_active.opacity(0.4),
        ] {
            let seen = over(fill, colors.background);
            assert!(contrast_ratio(adjusted.danger, seen) >= TEXT);
        }
    }

    /// The colors GPUI Kit 1.0 paints buttons with (gpui-component's
    /// `button.rs`), read from the theme as it reads them: fills from the
    /// tokens, text from the colors. For each variant and state, the text
    /// as seen and the fill as seen on `surface`.
    fn painted_buttons(
        theme: &gpui_kit::component::Theme,
        surface: Hsla,
    ) -> Vec<(String, Hsla, Hsla)> {
        let (tokens, colors) = (&theme.tokens, &theme.colors);
        let transparent = Hsla::transparent_black();
        let mut pairs: Vec<(String, Hsla, [Hsla; 3], [Hsla; 3])> = Vec::new();
        macro_rules! solid {
            ($name:literal, $fg:ident, $fill:ident, $hover:ident, $active:ident) => {
                pairs.push((
                    $name.into(),
                    colors.$fg,
                    [
                        tokens.$fill.color,
                        tokens.$hover.color,
                        tokens.$active.color,
                    ],
                    [colors.$fg; 3],
                ));
            };
        }
        solid!(
            "default",
            button_foreground,
            button,
            button_hover,
            button_active
        );
        solid!(
            "primary",
            button_primary_foreground,
            button_primary,
            button_primary_hover,
            button_primary_active
        );
        solid!(
            "secondary",
            button_secondary_foreground,
            button_secondary,
            button_secondary_hover,
            button_secondary_active
        );
        solid!(
            "danger",
            button_danger_foreground,
            button_danger,
            button_danger_hover,
            button_danger_active
        );
        solid!(
            "warning",
            button_warning_foreground,
            button_warning,
            button_warning_hover,
            button_warning_active
        );
        solid!(
            "success",
            button_success_foreground,
            button_success,
            button_success_hover,
            button_success_active
        );
        solid!(
            "info",
            button_info_foreground,
            button_info,
            button_info_hover,
            button_info_active
        );
        macro_rules! outline {
            ($name:literal, $fg:ident, $fill:ident, $hover:ident, $active:ident) => {
                pairs.push((
                    $name.into(),
                    colors.$fg,
                    [
                        tokens.$fill.color.opacity(0.1),
                        tokens.$hover.color.opacity(0.2),
                        tokens.$active.color.opacity(0.4),
                    ],
                    [colors.$fg; 3],
                ));
            };
        }
        outline!(
            "outline primary",
            primary,
            primary,
            primary_hover,
            primary_active
        );
        outline!(
            "outline secondary",
            secondary_foreground,
            secondary,
            secondary_hover,
            secondary_active
        );
        outline!(
            "outline danger",
            danger,
            danger,
            danger_hover,
            danger_active
        );
        outline!(
            "outline warning",
            warning,
            warning,
            warning_hover,
            warning_active
        );
        outline!(
            "outline success",
            success,
            success,
            success_hover,
            success_active
        );
        outline!("outline info", info, info, info_hover, info_active);
        let input_background = if theme.mode.is_dark() {
            colors.input.opacity(0.3)
        } else {
            colors.background
        };
        pairs.push((
            "outline default".into(),
            colors.button_foreground,
            [
                input_background,
                colors.input.opacity(0.5),
                colors.input.opacity(0.7),
            ],
            [colors.button_foreground; 3],
        ));
        let accent = if theme.mode.is_dark() {
            tokens.accent.color.opacity(0.5)
        } else {
            tokens.accent.color
        };
        pairs.push((
            "ghost".into(),
            colors.secondary_foreground,
            [transparent, accent, tokens.button_active.color],
            [
                colors.secondary_foreground,
                colors.accent_foreground,
                colors.secondary_foreground,
            ],
        ));
        pairs.push((
            "link".into(),
            colors.link,
            [transparent; 3],
            [colors.link, colors.link_hover, colors.link_active],
        ));
        pairs.push((
            "text".into(),
            colors.foreground,
            [transparent; 3],
            [
                colors.foreground.opacity(0.9),
                colors.foreground,
                colors.foreground.opacity(0.7),
            ],
        ));
        let mut painted = Vec::new();
        for (name, _, fills, texts) in pairs {
            for ((state, fill), text) in ["normal", "hovered", "pressed"]
                .iter()
                .zip(fills)
                .zip(texts)
            {
                let seen = over(fill, surface);
                painted.push((format!("{name} {state}"), over(text, seen), seen));
            }
        }
        painted
    }

    /// A theme GPUI Kit publishes is used as published: its colors below
    /// the minimum contrast are reported, and raised only when the user asks
    /// for the minimum contrast, apart from the protected tokens.
    #[gpui_kit::test]
    fn published_themes_are_raised_only_on_request(cx: &mut gpui_kit::TestAppContext) {
        use super::{ContrastReport, PROTECTED_TOKENS};
        use crate::shared::appearance::{Appearance, NoStorage, ThemeChoice};
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(std::rc::Rc::new(NoStorage), false, cx);
            Appearance::choose_theme(ThemeChoice::Published("alduin".into()), None, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let adjustments = ContrastReport::adjustments(cx);
            assert!(!adjustments.is_empty(), "the theme falls short");
            for adjustment in adjustments {
                assert_eq!(
                    adjustment.applied(),
                    PROTECTED_TOKENS.contains(&adjustment.token()),
                    "{}",
                    adjustment.token()
                );
            }
            Appearance::set_enforce_contrast(true, None, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                ContrastReport::adjustments(cx)
                    .iter()
                    .all(|adjustment| adjustment.applied())
            );
        });
    }

    /// Every button variant, in every state, is legible in the built-in
    /// themes as the client shows them, and so are the buttons of protected
    /// surfaces; the guard finds nothing left to correct.
    #[gpui_kit::test]
    fn every_button_is_legible_in_the_built_in_themes(cx: &mut gpui_kit::TestAppContext) {
        use crate::shared::appearance::{Appearance, Mode, NoStorage, ThemeChoice};
        use crate::shared::theme_parts::{SafeButton, safe_button_colors, safe_button_look};
        use gpui_kit::component::Theme;
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(std::rc::Rc::new(NoStorage), false, cx);
        });
        for choice in [ThemeChoice::Default, ThemeChoice::HighContrast] {
            for mode in [Mode::Light, Mode::Dark] {
                cx.update(|cx| {
                    Appearance::choose_theme(choice.clone(), None, cx);
                    Appearance::choose_mode(mode, None, cx);
                });
                cx.run_until_parked();
                cx.update(|cx| {
                    let theme = Theme::global(cx);
                    let mut failures = Vec::new();
                    for surface in [theme.background, theme.popover] {
                        for (name, text, fill) in painted_buttons(theme, surface) {
                            let ratio = contrast_ratio(text, fill);
                            if ratio < TEXT {
                                failures.push(format!("{name}: {ratio:.2}"));
                            }
                        }
                    }
                    for kind in [
                        SafeButton::Primary,
                        SafeButton::Danger,
                        SafeButton::Secondary,
                    ] {
                        // The tints, which any theme may fall back to, and
                        // what is drawn in this one.
                        let safe = safe_button_colors(kind, cx);
                        let tints = (
                            safe.text,
                            [safe.color.opacity(0.2), safe.hover, safe.active],
                        );
                        for (text, fills) in [tints, safe_button_look(kind, cx)] {
                            for surface in [theme.background, theme.popover] {
                                for fill in fills {
                                    let seen = over(fill, surface);
                                    let ratio = contrast_ratio(over(text, seen), seen);
                                    if ratio < TEXT {
                                        failures.push(format!("safe {kind:?}: {ratio:.2}"));
                                    }
                                }
                            }
                        }
                    }
                    assert!(failures.is_empty(), "{choice:?} {mode:?}: {failures:#?}");
                    // A protected confirmation's primary button stands out
                    // from its secondary one: their fills at rest differ by
                    // at least 3:1 (WCAG 1.4.11), as the theme's own primary
                    // does everywhere else; its danger button is the theme's
                    // own, as elsewhere.
                    let rest = |kind| over(safe_button_look(kind, cx).1[0], theme.popover);
                    let ratio =
                        contrast_ratio(rest(SafeButton::Primary), rest(SafeButton::Secondary));
                    assert!(
                        ratio >= 3.,
                        "{choice:?} {mode:?}: the primary against the secondary: {ratio:.2}"
                    );
                    assert_eq!(
                        safe_button_look(SafeButton::Danger, cx),
                        (
                            theme.button_danger_foreground,
                            [
                                theme.button_danger,
                                theme.button_danger_hover,
                                theme.button_danger_active
                            ]
                        ),
                        "{choice:?} {mode:?}"
                    );
                    assert!(
                        adjusted(&theme.colors, true).1.is_empty(),
                        "{choice:?} {mode:?}"
                    );
                });
            }
        }
    }
}
