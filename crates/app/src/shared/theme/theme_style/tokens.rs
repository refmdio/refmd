//! Theme design token variables and fingerprinting.

use std::collections::HashMap;

use gpui_kit::Hsla;
use gpui_kit::component::{Theme, ThemeColor};

use crate::shared::theme_values::css_hex;

/// Variables supplied from outside the stylesheet, by name with `--`: the
/// design tokens of the theme in use, which the stylesheet's own custom
/// properties can override, and the values of the theme's settings (themes
/// section 6), which take precedence over everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variables {
    pub(super) tokens: HashMap<String, String>,
    pub(super) settings: HashMap<String, String>,
}

impl Variables {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// The design tokens of `theme` (themes section 4.1): each color as
    /// `--{key with dots replaced by hyphens}`, such as
    /// `--primary-background`, and the fonts, the font size, and the radii.
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            tokens: token_variables(theme),
            settings: HashMap::new(),
        }
    }

    pub fn with_settings(mut self, settings: impl IntoIterator<Item = (String, String)>) -> Self {
        self.settings.extend(settings);
        self
    }
}

/// Where the theme keeps a color token.
type ColorOf = fn(&ThemeColor) -> Hsla;

/// The color tokens of GPUI Kit's theme format and where the theme keeps
/// them.
pub(super) const COLOR_TOKENS: &[(&str, ColorOf)] = &[
    ("accent.background", |c| c.accent),
    ("accent.foreground", |c| c.accent_foreground),
    ("accordion.background", |c| c.accordion),
    ("background", |c| c.background),
    ("border", |c| c.border),
    ("button.background", |c| c.button),
    ("button.active.background", |c| c.button_active),
    ("button.foreground", |c| c.button_foreground),
    ("button.hover.background", |c| c.button_hover),
    ("button.danger.background", |c| c.button_danger),
    ("button.danger.active.background", |c| {
        c.button_danger_active
    }),
    ("button.danger.foreground", |c| c.button_danger_foreground),
    ("button.danger.hover.background", |c| c.button_danger_hover),
    ("button.info.background", |c| c.button_info),
    ("button.info.active.background", |c| c.button_info_active),
    ("button.info.foreground", |c| c.button_info_foreground),
    ("button.info.hover.background", |c| c.button_info_hover),
    ("button.primary.background", |c| c.button_primary),
    ("button.primary.active.background", |c| {
        c.button_primary_active
    }),
    ("button.primary.foreground", |c| c.button_primary_foreground),
    ("button.primary.hover.background", |c| {
        c.button_primary_hover
    }),
    ("button.secondary.background", |c| c.button_secondary),
    ("button.secondary.active.background", |c| {
        c.button_secondary_active
    }),
    ("button.secondary.foreground", |c| {
        c.button_secondary_foreground
    }),
    ("button.secondary.hover.background", |c| {
        c.button_secondary_hover
    }),
    ("button.success.background", |c| c.button_success),
    ("button.success.active.background", |c| {
        c.button_success_active
    }),
    ("button.success.foreground", |c| c.button_success_foreground),
    ("button.success.hover.background", |c| {
        c.button_success_hover
    }),
    ("button.warning.background", |c| c.button_warning),
    ("button.warning.active.background", |c| {
        c.button_warning_active
    }),
    ("button.warning.foreground", |c| c.button_warning_foreground),
    ("button.warning.hover.background", |c| {
        c.button_warning_hover
    }),
    ("group_box.background", |c| c.group_box),
    ("group_box.foreground", |c| c.group_box_foreground),
    ("caret", |c| c.caret),
    ("chart.1", |c| c.chart_1),
    ("chart.2", |c| c.chart_2),
    ("chart.3", |c| c.chart_3),
    ("chart.4", |c| c.chart_4),
    ("chart.5", |c| c.chart_5),
    ("chart.bullish", |c| c.chart_bullish),
    ("chart.bearish", |c| c.chart_bearish),
    ("chart.grid", |c| c.chart_grid),
    ("danger.background", |c| c.danger),
    ("danger.active.background", |c| c.danger_active),
    ("danger.foreground", |c| c.danger_foreground),
    ("danger.hover.background", |c| c.danger_hover),
    ("description_list.label.background", |c| {
        c.description_list_label
    }),
    ("description_list.label.foreground", |c| {
        c.description_list_label_foreground
    }),
    ("drag.border", |c| c.drag_border),
    ("drop_target.background", |c| c.drop_target),
    ("foreground", |c| c.foreground),
    ("info.background", |c| c.info),
    ("info.active.background", |c| c.info_active),
    ("info.foreground", |c| c.info_foreground),
    ("info.hover.background", |c| c.info_hover),
    ("input.border", |c| c.input),
    ("link", |c| c.link),
    ("link.active", |c| c.link_active),
    ("link.hover", |c| c.link_hover),
    ("list.background", |c| c.list),
    ("list.active.background", |c| c.list_active),
    ("list.active.border", |c| c.list_active_border),
    ("list.even.background", |c| c.list_even),
    ("list.head.background", |c| c.list_head),
    ("list.hover.background", |c| c.list_hover),
    ("list.highlight.foreground", |c| c.list_highlight_foreground),
    ("muted.background", |c| c.muted),
    ("muted.foreground", |c| c.muted_foreground),
    ("popover.background", |c| c.popover),
    ("popover.foreground", |c| c.popover_foreground),
    ("primary.background", |c| c.primary),
    ("primary.active.background", |c| c.primary_active),
    ("primary.foreground", |c| c.primary_foreground),
    ("primary.hover.background", |c| c.primary_hover),
    ("progress.bar.background", |c| c.progress_bar),
    ("ring", |c| c.ring),
    ("scrollbar.background", |c| c.scrollbar),
    ("scrollbar.thumb.background", |c| c.scrollbar_thumb),
    ("scrollbar.thumb.hover.background", |c| {
        c.scrollbar_thumb_hover
    }),
    ("secondary.background", |c| c.secondary),
    ("secondary.active.background", |c| c.secondary_active),
    ("secondary.foreground", |c| c.secondary_foreground),
    ("secondary.hover.background", |c| c.secondary_hover),
    ("selection.background", |c| c.selection),
    ("sidebar.background", |c| c.sidebar),
    ("sidebar.accent.background", |c| c.sidebar_accent),
    ("sidebar.accent.foreground", |c| c.sidebar_accent_foreground),
    ("sidebar.border", |c| c.sidebar_border),
    ("sidebar.foreground", |c| c.sidebar_foreground),
    ("sidebar.primary.background", |c| c.sidebar_primary),
    ("sidebar.primary.foreground", |c| {
        c.sidebar_primary_foreground
    }),
    ("skeleton.background", |c| c.skeleton),
    ("slider.background", |c| c.slider_bar),
    ("slider.thumb.background", |c| c.slider_thumb),
    ("success.background", |c| c.success),
    ("success.foreground", |c| c.success_foreground),
    ("success.hover.background", |c| c.success_hover),
    ("success.active.background", |c| c.success_active),
    ("switch.background", |c| c.switch),
    ("switch.thumb.background", |c| c.switch_thumb),
    ("tab.background", |c| c.tab),
    ("tab.active.background", |c| c.tab_active),
    ("tab.active.foreground", |c| c.tab_active_foreground),
    ("tab_bar.background", |c| c.tab_bar),
    ("tab_bar.segmented.background", |c| c.tab_bar_segmented),
    ("tab.foreground", |c| c.tab_foreground),
    ("table.background", |c| c.table),
    ("table.active.background", |c| c.table_active),
    ("table.active.border", |c| c.table_active_border),
    ("table.even.background", |c| c.table_even),
    ("table.head.background", |c| c.table_head),
    ("table.head.foreground", |c| c.table_head_foreground),
    ("table.foot.background", |c| c.table_foot),
    ("table.foot.foreground", |c| c.table_foot_foreground),
    ("table.hover.background", |c| c.table_hover),
    ("table.row.border", |c| c.table_row_border),
    ("title_bar.background", |c| c.title_bar),
    ("title_bar.border", |c| c.title_bar_border),
    ("status_bar.background", |c| c.status_bar),
    ("status_bar.border", |c| c.status_bar_border),
    ("warning.background", |c| c.warning),
    ("warning.active.background", |c| c.warning_active),
    ("warning.hover.background", |c| c.warning_hover),
    ("warning.foreground", |c| c.warning_foreground),
    ("overlay", |c| c.overlay),
    ("window.border", |c| c.window_border),
    ("base.blue", |c| c.blue),
    ("base.blue.light", |c| c.blue_light),
    ("base.cyan", |c| c.cyan),
    ("base.cyan.light", |c| c.cyan_light),
    ("base.green", |c| c.green),
    ("base.green.light", |c| c.green_light),
    ("base.magenta", |c| c.magenta),
    ("base.magenta.light", |c| c.magenta_light),
    ("base.red", |c| c.red),
    ("base.red.light", |c| c.red_light),
    ("base.yellow", |c| c.yellow),
    ("base.yellow.light", |c| c.yellow_light),
];

/// A family name as a CSS string.
fn css_string(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Zero-allocation hash across every design token of `theme` (mode, fonts,
/// sizes, radii, and all 120+ `COLOR_TOKENS`) so `Appearance::variables_rc`
/// detects any `Theme` mutation reliably.
pub fn theme_fingerprint(theme: &Theme) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    theme.mode.is_dark().hash(&mut hasher);
    theme.font_family.as_ref().hash(&mut hasher);
    theme.mono_font_family.as_ref().hash(&mut hasher);
    f32::from(theme.font_size).to_bits().hash(&mut hasher);
    f32::from(theme.radius).to_bits().hash(&mut hasher);
    f32::from(theme.radius_lg).to_bits().hash(&mut hasher);
    for &(_, color_of) in COLOR_TOKENS {
        let c = color_of(&theme.colors);
        c.h.to_bits().hash(&mut hasher);
        c.s.to_bits().hash(&mut hasher);
        c.l.to_bits().hash(&mut hasher);
        c.a.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn token_variables(theme: &Theme) -> HashMap<String, String> {
    let mut tokens: HashMap<String, String> = COLOR_TOKENS
        .iter()
        .map(|(key, color)| {
            (
                format!("--{}", key.replace('.', "-")),
                css_hex(color(&theme.colors)),
            )
        })
        .collect();
    tokens.insert("--font-family".into(), css_string(&theme.font_family));
    tokens.insert(
        "--mono-font-family".into(),
        css_string(&theme.mono_font_family),
    );
    tokens.insert(
        "--font-size".into(),
        format!("{}px", f32::from(theme.font_size)),
    );
    tokens.insert("--radius".into(), format!("{}px", f32::from(theme.radius)));
    tokens.insert(
        "--radius-lg".into(),
        format!("{}px", f32::from(theme.radius_lg)),
    );
    for (name, color) in crate::shared::code_colors::variables(theme) {
        tokens.insert(name, css_hex(color));
    }
    tokens
}
