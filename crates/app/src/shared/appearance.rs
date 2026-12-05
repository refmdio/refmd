//! The interface's appearance (requirement F-APP-1, themes section 1): light
//! or dark, following the system unless the user chooses, and the theme in
//! use. The choice is kept on the device beside the interface's language, so
//! that it applies before sign-in, and it is applied to GPUI Kit's theme,
//! after which the contrast guard keeps the result accessible
//! (`shared::contrast`).

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry, ThemeSet};
use gpui_kit::*;

use super::contrast::{self, ContrastReport};
use super::theme_builtin;

/// Light or dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The system's appearance.
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    fn tag(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.tag() == tag)
    }
}

/// The theme in use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    /// GPUI Kit's default theme.
    #[default]
    Default,
    /// The built-in high-contrast theme.
    HighContrast,
    /// An installed theme package, by its identifier (themes section 2).
    Installed(String),
}

impl ThemeChoice {
    fn tag(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::HighContrast => "high-contrast",
            Self::Installed(id) => id,
        }
    }

    fn from_tag(tag: &str) -> Self {
        match tag {
            "default" | "" => Self::Default,
            "high-contrast" => Self::HighContrast,
            id => Self::Installed(id.to_owned()),
        }
    }
}

/// Where the appearance is kept: the data directory on the desktop, the
/// browser's storage on the web. Entries are small records and, later, theme
/// packages; none of them is secret.
pub trait AppearanceStorage: 'static {
    fn read(&self, name: &str) -> Option<Vec<u8>>;
    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String>;
    fn remove(&self, name: &str);
}

/// Keeps nothing, for tests and for clients without storage.
pub struct NoStorage;

impl AppearanceStorage for NoStorage {
    fn read(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    fn write(&self, _name: &str, _bytes: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn remove(&self, _name: &str) {}
}

/// The record of the user's choices.
const RECORD: &str = "appearance.json";

/// The appearance of this device's interface.
pub struct Appearance {
    mode: Mode,
    theme: ThemeChoice,
    /// Started with the default theme to recover from a theme (themes section
    /// 8); the choice is kept and applies again at the next start.
    safe: bool,
    storage: Rc<dyn AppearanceStorage>,
}

impl Global for Appearance {}

impl Default for Appearance {
    /// The default appearance, kept nowhere, for clients and tests that set
    /// up no storage.
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            theme: ThemeChoice::default(),
            safe: false,
            storage: Rc::new(NoStorage),
        }
    }
}

impl Appearance {
    /// Reads the user's choices from `storage`. With `safe`, the default
    /// theme is used whatever was chosen.
    pub fn init(storage: Rc<dyn AppearanceStorage>, safe: bool, cx: &mut App) {
        let (mode, theme) = read_record(storage.as_ref());
        cx.set_global(Self {
            mode,
            theme,
            safe,
            storage,
        });
        Self::apply(None, cx);
    }

    pub fn mode(cx: &App) -> Mode {
        cx.try_global::<Self>()
            .map(|appearance| appearance.mode)
            .unwrap_or_default()
    }

    pub fn theme(cx: &App) -> ThemeChoice {
        cx.try_global::<Self>()
            .map(|appearance| appearance.theme.clone())
            .unwrap_or_default()
    }

    /// Whether this start uses the default theme to recover from a theme.
    pub fn safe(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|appearance| appearance.safe)
    }

    /// Chooses light, dark, or the system's appearance, and keeps the choice.
    pub fn choose_mode(mode: Mode, window: Option<&mut Window>, cx: &mut App) {
        if cx
            .try_global::<Self>()
            .is_some_and(|appearance| appearance.mode == mode)
        {
            return;
        }
        cx.default_global::<Self>().mode = mode;
        Self::save(cx);
        Self::apply(window, cx);
    }

    /// Chooses the theme, and keeps the choice. Choosing ends the recovery
    /// started with the default theme.
    pub fn choose_theme(theme: ThemeChoice, window: Option<&mut Window>, cx: &mut App) {
        let appearance = cx.default_global::<Self>();
        appearance.theme = theme;
        appearance.safe = false;
        Self::save(cx);
        Self::apply(window, cx);
    }

    /// Uses the default theme now, keeping the user's choice for the next
    /// start ("Use the Default Theme", themes section 8).
    pub fn use_default_theme(window: Option<&mut Window>, cx: &mut App) {
        cx.default_global::<Self>().safe = true;
        Self::apply(window, cx);
    }

    fn save(cx: &App) {
        let Some(appearance) = cx.try_global::<Self>() else {
            return;
        };
        let record = serde_json::json!({
            "mode": appearance.mode.tag(),
            "theme": appearance.theme.tag(),
        });
        let _ = appearance
            .storage
            .write(RECORD, record.to_string().as_bytes());
    }

    /// Applies the choices: the theme's light and dark configurations, then
    /// the mode, light or dark, that the choice or the window's appearance
    /// gives. The contrast guard runs on the result.
    pub fn apply(window: Option<&mut Window>, cx: &mut App) {
        let (mode, theme, safe) = cx
            .try_global::<Self>()
            .map(|appearance| (appearance.mode, appearance.theme.clone(), appearance.safe))
            .unwrap_or_default();
        let (light, dark) = configurations(if safe { &ThemeChoice::Default } else { &theme }, cx);
        let appearance = window
            .as_ref()
            .map(|window| window.appearance())
            .unwrap_or_else(|| cx.window_appearance());
        let theme_mode = match mode {
            Mode::System => ThemeMode::from(appearance),
            Mode::Light => ThemeMode::Light,
            Mode::Dark => ThemeMode::Dark,
        };
        ContrastReport::clear(cx);
        {
            let theme = Theme::global_mut(cx);
            theme.light_theme = light;
            theme.dark_theme = dark;
        }
        Theme::change(theme_mode, window, cx);
        // The guard observes the theme; run it here as well, for a theme
        // that the change left equal to the previous one.
        contrast::guard(cx);
        cx.refresh_windows();
    }

    /// Follows the window's appearance while the user's choice is the
    /// system's.
    pub fn follow(window: &mut Window, cx: &mut App) {
        window
            .observe_window_appearance(|window, cx| {
                if Self::mode(cx) == Mode::System {
                    Self::apply(Some(window), cx);
                }
            })
            .detach();
        Self::apply(Some(window), cx);
    }
}

/// The user's mode and theme from the record, or the defaults.
fn read_record(storage: &dyn AppearanceStorage) -> (Mode, ThemeChoice) {
    let record = storage
        .read(RECORD)
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let Some(record) = record else {
        return Default::default();
    };
    let mode = record["mode"]
        .as_str()
        .and_then(Mode::from_tag)
        .unwrap_or_default();
    let theme = record["theme"]
        .as_str()
        .map(ThemeChoice::from_tag)
        .unwrap_or_default();
    (mode, theme)
}

/// The light and dark configurations of a theme. A theme that is not
/// available, such as a package that was removed, gives the default theme.
fn configurations(theme: &ThemeChoice, cx: &App) -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
    let registry = ThemeRegistry::global(cx);
    let default = (
        registry.default_light_theme().clone(),
        registry.default_dark_theme().clone(),
    );
    match theme {
        ThemeChoice::Default => default,
        ThemeChoice::HighContrast => {
            let set = theme_builtin::high_contrast();
            pair(&set).unwrap_or(default)
        }
        ThemeChoice::Installed(_) => default,
    }
}

/// The first light and the first dark configuration of a set; a set with
/// only one mode uses it for both.
pub(crate) fn pair(set: &ThemeSet) -> Option<(Rc<ThemeConfig>, Rc<ThemeConfig>)> {
    let light = set.themes.iter().find(|theme| !theme.mode.is_dark());
    let dark = set.themes.iter().find(|theme| theme.mode.is_dark());
    match (light, dark) {
        (Some(light), Some(dark)) => Some((Rc::new(light.clone()), Rc::new(dark.clone()))),
        (Some(only), None) | (None, Some(only)) => {
            let only = Rc::new(only.clone());
            Some((only.clone(), only))
        }
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use gpui_kit::TestAppContext;
    use gpui_kit::component::Theme;

    use super::{Appearance, AppearanceStorage, Mode, NoStorage, ThemeChoice};

    #[derive(Default)]
    pub struct MemoryStorage(RefCell<HashMap<String, Vec<u8>>>);

    impl AppearanceStorage for MemoryStorage {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
            self.0.borrow_mut().insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }

        fn remove(&self, name: &str) {
            self.0.borrow_mut().remove(name);
        }
    }

    #[gpui_kit::test]
    fn choices_are_kept_and_applied(cx: &mut TestAppContext) {
        let storage = Rc::new(MemoryStorage::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(storage.clone(), false, cx);
            Appearance::choose_mode(Mode::Dark, None, cx);
            assert!(cx.theme().mode.is_dark());
            Appearance::choose_theme(ThemeChoice::HighContrast, None, cx);
            assert_eq!(
                Theme::global(cx).theme_name().as_ref(),
                "High Contrast Dark"
            );
        });
        // A new start reads the choices back.
        cx.update(|cx| {
            Appearance::init(storage.clone(), false, cx);
            assert_eq!(Appearance::mode(cx), Mode::Dark);
            assert_eq!(Appearance::theme(cx), ThemeChoice::HighContrast);
            assert!(cx.theme().mode.is_dark());
            // Starting in recovery uses the default theme but keeps the
            // choice for the next start.
            Appearance::init(storage.clone(), true, cx);
            assert_eq!(Theme::global(cx).theme_name().as_ref(), "Default Dark");
            assert_eq!(Appearance::theme(cx), ThemeChoice::HighContrast);
            // Light ends in the default theme's light configuration.
            Appearance::choose_mode(Mode::Light, None, cx);
            assert!(!cx.theme().mode.is_dark());
        });
    }

    #[gpui_kit::test]
    fn a_missing_package_falls_back_to_the_default_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(Rc::new(NoStorage), false, cx);
            Appearance::choose_theme(ThemeChoice::Installed("org.example.gone".into()), None, cx);
            Appearance::choose_mode(Mode::Light, None, cx);
            assert_eq!(Theme::global(cx).theme_name().as_ref(), "Default Light");
        });
    }

    use gpui_kit::component::ActiveTheme as _;
}
