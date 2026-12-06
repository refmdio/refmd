//! The themes the clients include besides GPUI Kit's default: a
//! high-contrast theme in light and dark (requirement F-APP-1, themes
//! section 8). Text reaches 7:1 against its backgrounds (WCAG 2.2 AAA, 1.4.6)
//! and borders and focus indicators reach 3:1 or more.

use gpui_kit::component::{ThemeConfig, ThemeSet};

const HIGH_CONTRAST: &str = r##"{
  "name": "High Contrast",
  "author": "RefMD",
  "themes": [
    {
      "name": "High Contrast Light",
      "mode": "light",
      "radius": 4,
      "radius.lg": 6,
      "shadow": false,
      "colors": {
        "background": "#ffffff",
        "foreground": "#000000",
        "border": "#000000",
        "caret": "#000000",
        "ring": "#0030b0",
        "input.border": "#595959",
        "muted.background": "#f0f0f0",
        "muted.foreground": "#2b2b2b",
        "primary.background": "#002a9c",
        "primary.hover.background": "#00248a",
        "primary.active.background": "#001a66",
        "primary.foreground": "#ffffff",
        "secondary.background": "#f0f0f0",
        "secondary.hover.background": "#e0e0e0",
        "secondary.active.background": "#d0d0d0",
        "secondary.foreground": "#000000",
        "accent.background": "#e3e8ff",
        "accent.foreground": "#000000",
        "popover.background": "#ffffff",
        "popover.foreground": "#000000",
        "overlay": "#00000099",
        "sidebar.background": "#ffffff",
        "sidebar.foreground": "#000000",
        "sidebar.border": "#000000",
        "sidebar.accent.background": "#e3e8ff",
        "sidebar.accent.foreground": "#000000",
        "sidebar.primary.background": "#0030b0",
        "sidebar.primary.foreground": "#ffffff",
        "title_bar.background": "#ffffff",
        "title_bar.border": "#000000",
        "status_bar.background": "#ffffff",
        "status_bar.border": "#000000",
        "window.border": "#000000",
        "tab_bar.background": "#f0f0f0",
        "tab.background": "#f0f0f0",
        "tab.foreground": "#000000",
        "tab.active.background": "#ffffff",
        "tab.active.foreground": "#000000",
        "list.background": "#ffffff",
        "list.even.background": "#ffffff",
        "list.head.background": "#f0f0f0",
        "list.hover.background": "#ebebeb",
        "list.active.background": "#d6deff",
        "list.active.border": "#0030b0",
        "table.background": "#ffffff",
        "table.even.background": "#ffffff",
        "table.head.background": "#f0f0f0",
        "table.head.foreground": "#000000",
        "table.hover.background": "#ebebeb",
        "table.active.background": "#d6deff",
        "table.active.border": "#0030b0",
        "table.row.border": "#000000",
        "selection.background": "#9fb8ff",
        "link": "#0030b0",
        "link.hover": "#001a66",
        "link.active": "#001a66",
        "danger.background": "#740000",
        "danger.foreground": "#ffffff",
        "warning.background": "#573800",
        "warning.foreground": "#ffffff",
        "success.background": "#004d00",
        "success.foreground": "#ffffff",
        "info.background": "#004375",
        "info.foreground": "#ffffff",
        "button.danger.background": "#7f0000",
        "button.danger.hover.background": "#6b0000",
        "button.danger.active.background": "#570000",
        "button.danger.foreground": "#ffffff",
        "button.warning.background": "#613e00",
        "button.warning.hover.background": "#523400",
        "button.warning.active.background": "#432a00",
        "button.warning.foreground": "#ffffff",
        "button.success.background": "#004d00",
        "button.success.hover.background": "#004000",
        "button.success.active.background": "#003300",
        "button.success.foreground": "#ffffff",
        "button.info.background": "#004375",
        "button.info.hover.background": "#003862",
        "button.info.active.background": "#002d4f",
        "button.info.foreground": "#ffffff",
        "scrollbar.background": "#ffffff00",
        "scrollbar.thumb.background": "#000000aa",
        "scrollbar.thumb.hover.background": "#000000",
        "switch.background": "#5c5c5c",
        "slider.bar.background": "#0030b0",
        "slider.thumb.background": "#ffffff",
        "progress_bar.background": "#0030b0",
        "drag_border": "#0030b0",
        "drop_target.background": "#d6deff"
      }
    },
    {
      "name": "High Contrast Dark",
      "mode": "dark",
      "radius": 4,
      "radius.lg": 6,
      "shadow": false,
      "colors": {
        "background": "#000000",
        "foreground": "#ffffff",
        "border": "#ffffff",
        "caret": "#ffffff",
        "ring": "#ffd400",
        "input.border": "#999999",
        "muted.background": "#141414",
        "muted.foreground": "#dedede",
        "primary.background": "#ffd400",
        "primary.hover.background": "#ffe14d",
        "primary.active.background": "#ffea80",
        "primary.foreground": "#000000",
        "secondary.background": "#141414",
        "secondary.hover.background": "#262626",
        "secondary.active.background": "#333333",
        "secondary.foreground": "#ffffff",
        "accent.background": "#262626",
        "accent.foreground": "#ffffff",
        "popover.background": "#000000",
        "popover.foreground": "#ffffff",
        "overlay": "#000000cc",
        "sidebar.background": "#000000",
        "sidebar.foreground": "#ffffff",
        "sidebar.border": "#ffffff",
        "sidebar.accent.background": "#262626",
        "sidebar.accent.foreground": "#ffffff",
        "sidebar.primary.background": "#ffd400",
        "sidebar.primary.foreground": "#000000",
        "title_bar.background": "#000000",
        "title_bar.border": "#ffffff",
        "status_bar.background": "#000000",
        "status_bar.border": "#ffffff",
        "window.border": "#ffffff",
        "tab_bar.background": "#141414",
        "tab.background": "#141414",
        "tab.foreground": "#ffffff",
        "tab.active.background": "#000000",
        "tab.active.foreground": "#ffffff",
        "list.background": "#000000",
        "list.even.background": "#000000",
        "list.head.background": "#141414",
        "list.hover.background": "#262626",
        "list.active.background": "#3d3300",
        "list.active.border": "#ffd400",
        "table.background": "#000000",
        "table.even.background": "#000000",
        "table.head.background": "#141414",
        "table.head.foreground": "#ffffff",
        "table.hover.background": "#262626",
        "table.active.background": "#3d3300",
        "table.active.border": "#ffd400",
        "table.row.border": "#ffffff",
        "selection.background": "#5c4d00",
        "link": "#8ab4ff",
        "link.hover": "#b8d1ff",
        "link.active": "#b8d1ff",
        "danger.background": "#ff8a8a",
        "danger.foreground": "#000000",
        "warning.background": "#ffd400",
        "warning.foreground": "#000000",
        "success.background": "#7ee787",
        "success.foreground": "#000000",
        "info.background": "#8ad1ff",
        "info.foreground": "#000000",
        "button.danger.background": "#ff8a8a",
        "button.danger.hover.background": "#ffa3a3",
        "button.danger.active.background": "#ffbdbd",
        "button.danger.foreground": "#000000",
        "button.warning.background": "#ffd400",
        "button.warning.hover.background": "#ffe14d",
        "button.warning.active.background": "#ffea80",
        "button.warning.foreground": "#000000",
        "button.success.background": "#7ee787",
        "button.success.hover.background": "#9aeda1",
        "button.success.active.background": "#b6f2bb",
        "button.success.foreground": "#000000",
        "button.info.background": "#8ad1ff",
        "button.info.hover.background": "#a6dcff",
        "button.info.active.background": "#c2e7ff",
        "button.info.foreground": "#000000",
        "scrollbar.background": "#00000000",
        "scrollbar.thumb.background": "#ffffffaa",
        "scrollbar.thumb.hover.background": "#ffffff",
        "switch.background": "#8c8c8c",
        "slider.bar.background": "#ffd400",
        "slider.thumb.background": "#000000",
        "progress_bar.background": "#ffd400",
        "drag_border": "#ffd400",
        "drop_target.background": "#3d3300"
      }
    }
  ]
}"##;

/// The high-contrast theme, light and dark.
/// GPUI Kit's default dark theme with the window's frame — the sidebars,
/// the tabs, and the status bar — a shade lighter than the document, as its
/// tab bar and status bar are, rather than the document's own color, so
/// that the frame and the document are told apart as in the light theme.
pub fn default_dark(base: &ThemeConfig) -> ThemeConfig {
    let mut theme = base.clone();
    theme.colors.sidebar = base.colors.tab_bar.clone();
    theme
}

pub fn high_contrast() -> ThemeSet {
    serde_json::from_str(HIGH_CONTRAST).expect("the high-contrast theme is valid")
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::component::Theme;

    use super::*;
    use crate::shared::contrast::{adjusted, contrast_ratio};

    /// In both default themes the window's frame and the document have
    /// colors of their own.
    #[gpui_kit::test]
    fn the_default_themes_tell_the_frame_from_the_document(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let registry = gpui_kit::component::ThemeRegistry::global(cx);
            let light = registry.default_light_theme().as_ref().clone();
            let dark = default_dark(registry.default_dark_theme());
            for config in [light, dark] {
                let mut theme = Theme::default();
                theme.apply_config(&Rc::new(config.clone()));
                let colors = theme.colors;
                // A visible step of lightness, not a rounding difference.
                let step = |a: gpui_kit::Hsla, b: gpui_kit::Hsla| (a.l - b.l).abs();
                assert!(
                    step(colors.sidebar, colors.background) >= 0.015,
                    "{}",
                    config.name
                );
                assert!(
                    step(colors.sidebar_accent, colors.sidebar) >= 0.015,
                    "{}",
                    config.name
                );
            }
        });
    }

    /// Text pairs of the theme reach 7:1 (AAA) without adjustment.
    #[test]
    fn the_high_contrast_theme_reaches_aaa() {
        for config in high_contrast().themes {
            let mut theme = Theme::default();
            theme.apply_config(&Rc::new(config.clone()));
            let colors = theme.colors;
            let pairs = [
                ("foreground", colors.foreground, colors.background),
                ("muted", colors.muted_foreground, colors.background),
                (
                    "muted on secondary",
                    colors.muted_foreground,
                    colors.secondary,
                ),
                ("sidebar", colors.sidebar_foreground, colors.sidebar),
                ("primary", colors.primary_foreground, colors.primary),
                ("secondary", colors.secondary_foreground, colors.secondary),
                ("accent", colors.accent_foreground, colors.accent),
                ("tab", colors.tab_foreground, colors.tab_bar),
                ("link", colors.link, colors.background),
                ("danger", colors.danger, colors.background),
                ("danger text", colors.danger_foreground, colors.danger),
                ("popover", colors.popover_foreground, colors.popover),
            ];
            for (name, text, background) in pairs {
                let ratio = contrast_ratio(text, background);
                assert!(ratio >= 7., "{} {name}: {ratio}", config.name);
            }
            let css = |color: gpui_kit::Hsla| {
                let rgba = gpui_kit::Rgba::from(color);
                let byte = |value: f32| (value * 255.).round() as u8;
                format!(
                    "#{:02x}{:02x}{:02x}{:02x}",
                    byte(rgba.r),
                    byte(rgba.g),
                    byte(rgba.b),
                    byte(rgba.a)
                )
            };
            assert!(contrast_ratio(colors.ring, colors.background) >= 3.);
            assert!(contrast_ratio(colors.input, colors.background) >= 3.);
            // The guard has nothing to change.
            let changes: Vec<String> = adjusted(&colors, true)
                .1
                .iter()
                .map(|change| {
                    format!(
                        "{} {} -> {}",
                        change.token(),
                        css(change.before()),
                        css(change.after())
                    )
                })
                .collect();
            assert!(changes.is_empty(), "{}: {changes:#?}", config.name);
        }
    }
}
