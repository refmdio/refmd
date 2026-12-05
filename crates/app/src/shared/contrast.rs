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
}

/// A rule of the guard: the token drawn on the given backgrounds, at least
/// `ratio`, and the tokens that take the same color.
struct Rule {
    token: &'static str,
    color: fn(&ThemeColor) -> Hsla,
    set: fn(&mut ThemeColor, Hsla),
    backgrounds: fn(&ThemeColor) -> Vec<Hsla>,
    ratio: f32,
}

macro_rules! rule {
    ($token:literal, $field:ident $(= $mirror:ident)*, [$($background:ident),+], $ratio:expr) => {
        Rule {
            token: $token,
            color: |colors| colors.$field,
            set: |colors, color| {
                colors.$field = color;
                $(colors.$mirror = color;)*
            },
            backgrounds: |colors| {
                let base = colors.background;
                vec![$(over(colors.$background, base)),+]
            },
            ratio: $ratio,
        }
    };
}

/// The pairs the interface draws. The order matters: a background adjusted
/// by an earlier rule is what later rules measure against.
fn rules() -> [Rule; 21] {
    [
        rule!(
            "foreground",
            foreground,
            [background, secondary, sidebar, popover],
            TEXT
        ),
        rule!(
            "muted.foreground",
            muted_foreground,
            [background, secondary, sidebar, popover],
            TEXT
        ),
        rule!("sidebar.foreground", sidebar_foreground, [sidebar], TEXT),
        rule!(
            "sidebar.accent.foreground",
            sidebar_accent_foreground,
            [sidebar_accent],
            TEXT
        ),
        rule!(
            "sidebar.primary.foreground",
            sidebar_primary_foreground,
            [sidebar_primary],
            TEXT
        ),
        rule!("popover.foreground", popover_foreground, [popover], TEXT),
        rule!(
            "primary.foreground",
            primary_foreground = button_primary_foreground,
            [primary],
            TEXT
        ),
        rule!(
            "secondary.foreground",
            secondary_foreground = button_secondary_foreground,
            [secondary],
            TEXT
        ),
        rule!("accent.foreground", accent_foreground, [accent], TEXT),
        rule!("tab.foreground", tab_foreground, [tab_bar], TEXT),
        rule!(
            "tab.active.foreground",
            tab_active_foreground,
            [tab_active],
            TEXT
        ),
        rule!(
            "table.head.foreground",
            table_head_foreground,
            [table_head],
            TEXT
        ),
        rule!("link", link, [background], TEXT),
        rule!(
            "danger.background",
            danger = button_danger,
            [background],
            TEXT
        ),
        rule!(
            "danger.foreground",
            danger_foreground = button_danger_foreground,
            [danger],
            TEXT
        ),
        rule!("warning.background", warning, [background], TEXT),
        rule!("success.background", success, [background], TEXT),
        rule!("info.background", info, [background], TEXT),
        rule!("caret", caret, [background], EDGE),
        rule!("input.border", input, [background], EDGE),
        rule!("ring", ring, [background], EDGE),
    ]
}

/// `color` drawn over `base`: the opaque color the eye sees.
fn over(color: Hsla, base: Hsla) -> Hsla {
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
    let enough = |color: Hsla| {
        backgrounds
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
            let away_from_light = backgrounds
                .first()
                .is_some_and(|background| background.l >= 0.5);
            Hsla {
                l: if away_from_light { 0. } else { 1. },
                ..opaque
            }
        }
    }
}

/// The tokens that security warnings, confirmations, and codes are drawn
/// with: they keep their contrast in every theme (themes section 8).
pub const PROTECTED_TOKENS: [&str; 11] = [
    "foreground",
    "muted.foreground",
    "popover.foreground",
    "primary.foreground",
    "secondary.foreground",
    "danger.background",
    "danger.foreground",
    "warning.background",
    "caret",
    "input.border",
    "ring",
];

/// The colors of `colors` adjusted to the rules, with the adjustments. With
/// `all`, every color that falls short is raised; otherwise only those of
/// [`PROTECTED_TOKENS`], and the others are reported.
pub fn adjusted(colors: &ThemeColor, all: bool) -> (ThemeColor, Vec<Adjustment>) {
    let mut colors = *colors;
    let mut adjustments = Vec::new();
    for rule in rules() {
        let before = (rule.color)(&colors);
        let after = with_contrast(before, &(rule.backgrounds)(&colors), rule.ratio);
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
    // The built-in themes are kept conforming (requirement 2.5); others are
    // free, apart from the protected tokens, unless the user asks for the
    // minimum contrast everywhere.
    let all = !super::appearance::Appearance::installed_theme_in_use(cx)
        || super::appearance::Appearance::enforce_contrast(cx);
    let (colors, adjustments) = adjusted(&Theme::global(cx).colors, all);
    if adjustments.is_empty() {
        return;
    }
    if adjustments.iter().any(|adjustment| adjustment.applied) {
        Theme::global_mut(cx).colors = colors;
        Theme::sync_base(cx);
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
    fn mirrored_tokens_follow_their_source() {
        let mut colors = ThemeColor::default();
        colors.background = hsla(0., 0., 1.);
        colors.danger = hsla(0., 0.8, 0.8);
        let (adjusted, _) = adjusted(&colors, true);
        assert_eq!(adjusted.button_danger, adjusted.danger);
        assert!(contrast_ratio(adjusted.danger, colors.background) >= TEXT);
    }
}
