//! The themes the clients include besides GPUI Kit's default: a
//! high-contrast theme in light and dark (requirement F-APP-1, themes
//! section 8), whose text reaches 7:1 against its backgrounds (WCAG 2.2 AAA,
//! 1.4.6) and whose borders and focus indicators reach 3:1 or more; and the
//! themes GPUI Kit publishes, as released with the version the clients use
//! (`assets/themes`).

use std::sync::LazyLock;

use gpui_kit::component::{ThemeConfig, ThemeSet};

/// A theme GPUI Kit publishes, as the clients offer it: a light and a dark
/// configuration, or one configuration for both.
#[derive(Clone)]
pub struct Published {
    /// What the choice of the theme is kept as: the name of its file, or,
    /// for a file with several dark or several light configurations, one
    /// choice for each, named after it in lowercase with hyphens.
    pub slug: String,
    pub name: String,
    pub author: Option<String>,
    pub url: Option<String>,
    pub light: ThemeConfig,
    pub dark: ThemeConfig,
}

/// GPUI Kit's theme files, by their names.
const PUBLISHED: [(&str, &str); 21] = [
    (
        "adventure",
        include_str!("../../../assets/themes/adventure.json"),
    ),
    ("alduin", include_str!("../../../assets/themes/alduin.json")),
    (
        "asciinema",
        include_str!("../../../assets/themes/asciinema.json"),
    ),
    ("aurora", include_str!("../../../assets/themes/aurora.json")),
    ("ayu", include_str!("../../../assets/themes/ayu.json")),
    (
        "catppuccin",
        include_str!("../../../assets/themes/catppuccin.json"),
    ),
    (
        "everforest",
        include_str!("../../../assets/themes/everforest.json"),
    ),
    (
        "fahrenheit",
        include_str!("../../../assets/themes/fahrenheit.json"),
    ),
    (
        "flexoki",
        include_str!("../../../assets/themes/flexoki.json"),
    ),
    (
        "gruvbox",
        include_str!("../../../assets/themes/gruvbox.json"),
    ),
    ("harper", include_str!("../../../assets/themes/harper.json")),
    ("hybrid", include_str!("../../../assets/themes/hybrid.json")),
    (
        "jellybeans",
        include_str!("../../../assets/themes/jellybeans.json"),
    ),
    ("kibble", include_str!("../../../assets/themes/kibble.json")),
    (
        "macos-classic",
        include_str!("../../../assets/themes/macos-classic.json"),
    ),
    (
        "mellifluous",
        include_str!("../../../assets/themes/mellifluous.json"),
    ),
    (
        "molokai",
        include_str!("../../../assets/themes/molokai.json"),
    ),
    (
        "solarized",
        include_str!("../../../assets/themes/solarized.json"),
    ),
    (
        "spaceduck",
        include_str!("../../../assets/themes/spaceduck.json"),
    ),
    (
        "tokyonight",
        include_str!("../../../assets/themes/tokyonight.json"),
    ),
    (
        "twilight",
        include_str!("../../../assets/themes/twilight.json"),
    ),
];

/// The themes GPUI Kit publishes, in the order of their names.
pub fn published() -> &'static [Published] {
    static THEMES: LazyLock<Vec<Published>> = LazyLock::new(|| {
        let mut themes: Vec<Published> = PUBLISHED
            .iter()
            .flat_map(|(file, json)| {
                let set: ThemeSet =
                    serde_json::from_str(json).expect("GPUI Kit's theme files are valid");
                choices(file, &set)
            })
            .collect();
        themes.sort_by_key(|theme| theme.name.to_lowercase());
        themes
    });
    &THEMES
}

/// The published theme kept as `slug`.
pub fn find(slug: &str) -> Option<&'static Published> {
    published().iter().find(|theme| theme.slug == slug)
}

/// The choices a theme file offers: one for its light and dark
/// configurations, or, where it has several of one mode, one for each of
/// them, paired with its first configuration of the other mode.
fn choices(file: &str, set: &ThemeSet) -> Vec<Published> {
    let (lights, darks): (Vec<&ThemeConfig>, Vec<&ThemeConfig>) =
        set.themes.iter().partition(|theme| !theme.mode.is_dark());
    let published =
        |slug: String, name: String, light: &ThemeConfig, dark: &ThemeConfig| Published {
            slug,
            name,
            author: set.author.as_ref().map(ToString::to_string),
            url: set.url.as_ref().map(ToString::to_string),
            light: light.clone(),
            dark: dark.clone(),
        };
    let several = if darks.len() > 1 {
        Some((&darks, lights.first()))
    } else if lights.len() > 1 {
        Some((&lights, darks.first()))
    } else {
        None
    };
    match several {
        Some((variants, other)) => variants
            .iter()
            .map(|variant| {
                let other = other.copied().unwrap_or(variant);
                let (light, dark) = if variant.mode.is_dark() {
                    (other, *variant)
                } else {
                    (*variant, other)
                };
                published(slug(&variant.name), variant.name.to_string(), light, dark)
            })
            .collect(),
        None => {
            let Some(first) = set.themes.first() else {
                return Vec::new();
            };
            let light = lights.first().copied().unwrap_or(first);
            let dark = darks.first().copied().unwrap_or(first);
            vec![published(
                file.to_owned(),
                set.name.to_string(),
                light,
                dark,
            )]
        }
    }
}

/// A name in lowercase with hyphens between its words.
fn slug(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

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
        "slider.background": "#0030b0",
        "slider.thumb.background": "#ffffff",
        "progress.bar.background": "#0030b0",
        "drag.border": "#0030b0",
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
        "slider.background": "#ffd400",
        "slider.thumb.background": "#000000",
        "progress.bar.background": "#ffd400",
        "drag.border": "#ffd400",
        "drop_target.background": "#3d3300"
      }
    }
  ]
}"##;

/// GPUI Kit's default dark theme with the window's frame — the sidebars,
/// the tabs, and the status bar — a shade lighter than the document, as its
/// tab bar and status bar are, rather than the document's own color, so
/// that the frame and the document are told apart as in the light theme,
/// and with the client's code colors.
pub fn default_dark(base: &ThemeConfig) -> ThemeConfig {
    let mut theme = base.clone();
    theme.colors.sidebar = base.colors.tab_bar.clone();
    theme.highlight = Some(crate::shared::code_colors::own(true, false));
    theme
}

/// GPUI Kit's default light theme, with the client's code colors.
pub fn default_light(base: &ThemeConfig) -> ThemeConfig {
    let mut theme = base.clone();
    theme.highlight = Some(crate::shared::code_colors::own(false, false));
    theme
}

/// The high-contrast theme, light and dark, with code colors of 7:1 or more.
pub fn high_contrast() -> ThemeSet {
    let mut set: ThemeSet =
        serde_json::from_str(HIGH_CONTRAST).expect("the high-contrast theme is valid");
    for theme in &mut set.themes {
        theme.highlight = Some(crate::shared::code_colors::own(theme.mode.is_dark(), true));
    }
    set
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::component::Theme;

    use super::*;
    use crate::shared::contrast::{adjusted, contrast_ratio};

    /// Every theme file GPUI Kit publishes is offered, one choice for each
    /// of its dark configurations where it has several, paired with its
    /// light one; a theme of one mode serves both.
    #[test]
    fn every_published_theme_is_offered() {
        let themes = published();
        assert_eq!(themes.len(), 26);
        let slugs: std::collections::HashSet<&str> =
            themes.iter().map(|theme| theme.slug.as_str()).collect();
        assert_eq!(slugs.len(), themes.len(), "slugs are unique");
        for theme in themes {
            // Distinct from the other choices' tags and installed themes'
            // identifiers, which have dots.
            assert!(!theme.slug.contains('.'), "{}", theme.slug);
            assert!(!["default", "high-contrast", ""].contains(&theme.slug.as_str()));
            for config in [&theme.light, &theme.dark] {
                let mut applied = Theme::default();
                applied.apply_config(&Rc::new(config.clone()));
            }
        }
        let mocha = find("catppuccin-mocha").unwrap();
        assert_eq!(
            (mocha.light.name.as_ref(), mocha.dark.name.as_ref()),
            ("Catppuccin Latte", "Catppuccin Mocha")
        );
        let storm = find("tokyo-storm").unwrap();
        assert_eq!(
            (storm.light.name.as_ref(), storm.dark.name.as_ref()),
            ("Tokyo Storm", "Tokyo Storm")
        );
        let ayu = find("ayu").unwrap();
        assert_eq!(ayu.name, "Ayu");
        assert_eq!(
            (ayu.light.name.as_ref(), ayu.dark.name.as_ref()),
            ("Ayu Light", "Ayu Dark")
        );
    }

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
