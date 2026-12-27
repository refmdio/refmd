//! The interface's appearance (requirements F-APP-1 and F-APP-4, themes
//! sections 1, 8, and 9): light or dark, following the system unless the
//! user chooses, and the theme in use, built in or installed. The choices
//! and the installed themes are kept on the device, apart from any account,
//! so that they apply before sign-in. They are applied to GPUI Kit's theme,
//! after which the contrast guard keeps the result accessible
//! (`shared::contrast`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use futures::future::LocalBoxFuture;
use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::shared::contrast::{self, ContrastReport};
use crate::shared::theme_builtin;
use crate::shared::theme_package::{self, MAX_PACKAGE, PackageError, ThemePackage};
use crate::shared::theme_settings::{self, Setting, SettingValue};
use crate::shared::theme_store::{self, InstalledTheme, Plan, Source};
use crate::shared::theme_style::{Stylesheet, Variables, Vocabulary};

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
    /// A theme GPUI Kit publishes, by what its choice is kept as.
    Published(String),
    /// An installed theme, by its identifier (themes section 2).
    Installed(String),
}

impl ThemeChoice {
    fn tag(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::HighContrast => "high-contrast",
            Self::Published(slug) => slug,
            Self::Installed(id) => id,
        }
    }

    /// The choice kept as `tag`. Installed themes' identifiers have dots,
    /// which the other choices' tags have not. Also accepts legacy CLI aliases
    /// (`"high_contrast"` and `"installed:<id>"`).
    fn from_tag(tag: &str) -> Self {
        let canonical = refmd_model::canonicalize_theme_tag(tag);
        match canonical.as_str() {
            "default" => Self::Default,
            "high-contrast" => Self::HighContrast,
            slug if theme_builtin::find(slug).is_some() => Self::Published(slug.to_owned()),
            id => Self::Installed(id.to_owned()),
        }
    }

    /// The theme's name, as the appearance settings list it.
    pub fn name(&self, cx: &App) -> SharedString {
        match self {
            Self::Default => crate::i18n::tr("theme.default"),
            Self::HighContrast => crate::i18n::tr("theme.high_contrast"),
            Self::Published(slug) => theme_builtin::find(slug)
                .map(|theme| SharedString::from(theme.name.clone()))
                .unwrap_or_else(|| crate::i18n::tr("theme.default")),
            Self::Installed(id) => Appearance::installed(cx)
                .iter()
                .find(|installed| &installed.id == id)
                .map(|installed| SharedString::from(installed.name.clone()))
                .unwrap_or_else(|| SharedString::from(id.clone())),
        }
    }
}

/// What the appearance needs from the client: where it keeps the record of
/// the user's choices and the theme packages, how the user picks a package
/// file, and how a package is downloaded. Nothing kept here is secret.
pub trait AppearanceHost: 'static {
    /// A small record.
    fn read(&self, name: &str) -> Option<Vec<u8>>;
    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String>;
    fn remove(&self, name: &str);

    /// A package, which may be large and is read asynchronously in the
    /// browser.
    fn read_package(&self, name: &str) -> LocalBoxFuture<'static, Option<Vec<u8>>> {
        Box::pin(futures::future::ready(self.read(name)))
    }

    fn write_package(
        &self,
        name: &str,
        bytes: Vec<u8>,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(futures::future::ready(self.write(name, &bytes)))
    }

    fn remove_package(&self, name: &str) {
        self.remove(name);
    }

    /// Lets the user pick a package file; `None` when the user cancels.
    fn pick_package(
        &self,
        _cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Option<Vec<u8>>, String>> {
        Box::pin(futures::future::ready(Ok(None)))
    }

    /// Downloads the package at an address that [`theme_store::theme_address`]
    /// accepted.
    fn download(
        &self,
        _address: &str,
        _cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Vec<u8>, String>> {
        Box::pin(futures::future::ready(Err(
            "downloads are not available".to_owned()
        )))
    }
}

/// Keeps nothing, for tests and for clients without storage.
pub struct NoStorage;

impl AppearanceHost for NoStorage {
    fn read(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    fn write(&self, _name: &str, _bytes: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn remove(&self, _name: &str) {}
}

/// The record of the user's choices and the installed themes.
const RECORD: &str = "appearance.json";

/// Why installing a theme did not happen.
#[derive(Clone, Debug, PartialEq)]
pub enum InstallError {
    /// The package is not a valid theme.
    Package(PackageError),
    /// The package claims an installed theme's identifier from another
    /// source; installing it replaces that theme, named here, if the user
    /// agrees.
    Replaces(String),
    /// The package could not be read, downloaded, or stored.
    Failed(String),
}

/// What installing did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installed {
    /// A theme was installed and is now in use.
    New(String),
    /// An installed theme was updated or replaced.
    Changed(String),
    /// The package was already installed.
    Unchanged(String),
}

/// An update of an installed theme, offered to the user.
#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    pub source: Source,
    pub bytes: Vec<u8>,
}

/// Maximum size (2 MiB) of a `.refmd-theme` package synced across devices via
/// E2EE `AccountPreferences`.
pub use refmd_model::MAX_SYNCED_THEME_BYTES;

pub struct Appearance {
    mode: Mode,
    theme: ThemeChoice,
    /// Started with the default theme to recover from a theme (themes section
    /// 8); the choice is kept and applies again at the next start.
    safe: bool,
    /// Whether every theme's colors are raised to the minimum contrast
    /// (themes section 8).
    enforce_contrast: bool,
    /// Whether the ribbon, the bar of commands at the window's left edge,
    /// is shown.
    show_ribbon: bool,
    installed: Vec<InstalledTheme>,
    /// The package of the installed theme in use, once read.
    loaded: Option<Rc<ThemePackage>>,
    /// The loaded package's stylesheet, parsed.
    stylesheet: Option<Rc<Stylesheet>>,
    /// The loaded package's images, by path, such as `images/back.webp`.
    images: HashMap<String, Arc<Image>>,
    /// Fonts of the loaded package that the text system refused.
    font_failures: Vec<String>,
    /// The hash of a package being read.
    loading: Option<String>,
    host: Rc<dyn AppearanceHost>,
    /// Optional callback invoked when user-chosen appearance settings change,
    /// so the workbench can persist them to synced account preferences.
    sync_callback: Option<Rc<dyn Fn(String)>>,
    package_sync_callback: Option<Rc<dyn Fn(String)>>,
    /// Hash of the active `.refmd-theme` package last pushed (or `""` for a
    /// built-in theme), so unrelated appearance tweaks don't re-upload the
    /// entire archive.
    last_synced_package: Option<String>,
    /// Cached stylesheet variables (`Rc<Variables>`), keyed by theme
    /// fingerprint and invalidated whenever the theme or its settings change.
    cached_variables: RefCell<Option<(u64, Rc<Variables>)>>,
}

/// Optional callback invoked when the interface language changes, so the
/// workbench can persist it to synced account preferences.
pub struct LanguageSync(Option<Rc<dyn Fn(Option<crate::i18n::Language>)>>);

impl Global for LanguageSync {}

impl LanguageSync {
    pub fn set(callback: Rc<dyn Fn(Option<crate::i18n::Language>)>, cx: &mut App) {
        cx.set_global(Self(Some(callback)));
    }

    pub fn clear(cx: &mut App) {
        cx.set_global(Self(None));
    }

    pub fn notify(choice: Option<crate::i18n::Language>, cx: &App) {
        if let Some(cb) = cx.try_global::<Self>().and_then(|g| g.0.as_ref()) {
            cb(choice);
        }
    }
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
            enforce_contrast: false,
            show_ribbon: true,
            installed: Vec::new(),
            loaded: None,
            stylesheet: None,
            images: HashMap::new(),
            font_failures: Vec::new(),
            loading: None,
            host: Rc::new(NoStorage),
            sync_callback: None,
            package_sync_callback: None,
            last_synced_package: None,
            cached_variables: RefCell::new(None),
        }
    }
}

impl Appearance {
    /// Reads the user's choices from `host`. With `safe`, the default theme
    /// is used whatever was chosen.
    pub fn init(host: Rc<dyn AppearanceHost>, safe: bool, cx: &mut App) {
        let record = read_record(host.as_ref());
        cx.set_global(Self {
            mode: record.mode,
            theme: record.theme,
            safe,
            enforce_contrast: record.enforce_contrast,
            show_ribbon: record.show_ribbon,
            installed: record.installed,
            loaded: None,
            stylesheet: None,
            images: HashMap::new(),
            font_failures: Vec::new(),
            loading: None,
            host,
            sync_callback: None,
            package_sync_callback: None,
            last_synced_package: None,
            cached_variables: RefCell::new(None),
        });
        // Computed styles of parts depend on the theme, including its font
        // size, which the user's zoom changes.
        crate::shared::theme_parts::invalidate(cx);
        cx.observe_global::<Theme>(crate::shared::theme_parts::invalidate)
            .detach();
        Self::apply(None, cx);
    }

    /// Switches appearance storage to `host` (e.g. when activating another
    /// account), clearing any previous account's loaded theme, sync callback,
    /// and cached styles before applying the new account's choices.
    pub fn switch_host(host: Rc<dyn AppearanceHost>, window: Option<&mut Window>, cx: &mut App) {
        let safe = cx.try_global::<Self>().is_some_and(|a| a.safe);
        let record = read_record(host.as_ref());
        cx.set_global(Self {
            mode: record.mode,
            theme: record.theme,
            safe,
            enforce_contrast: record.enforce_contrast,
            show_ribbon: record.show_ribbon,
            installed: record.installed,
            loaded: None,
            stylesheet: None,
            images: HashMap::new(),
            font_failures: Vec::new(),
            loading: None,
            host,
            sync_callback: None,
            package_sync_callback: None,
            last_synced_package: None,
            cached_variables: RefCell::new(None),
        });
        crate::shared::theme_parts::invalidate(cx);
        Self::apply(window, cx);
    }

    /// Resets appearance to the built-in default with no persistent storage
    /// (used when signed out so no account's theme leaks to the sign-in screen
    /// or to another account).
    pub fn reset_to_default(window: Option<&mut Window>, cx: &mut App) {
        LanguageSync::clear(cx);
        Self::switch_host(Rc::new(NoStorage), window, cx);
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

    /// Whether every theme's colors are raised to the minimum contrast.
    pub fn enforce_contrast(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|appearance| appearance.enforce_contrast)
    }

    /// Raises every theme's colors to the minimum contrast, or with `false`
    /// only measures them, and keeps the choice.
    pub fn set_enforce_contrast(enforce: bool, window: Option<&mut Window>, cx: &mut App) {
        cx.default_global::<Self>().enforce_contrast = enforce;
        Self::save(cx);
        Self::apply(window, cx);
    }

    /// Whether the ribbon is shown at the window's left edge.
    pub fn show_ribbon(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_none_or(|appearance| appearance.show_ribbon)
    }

    /// Shows or hides the ribbon, and keeps the choice.
    pub fn set_show_ribbon(show: bool, cx: &mut App) {
        cx.default_global::<Self>().show_ribbon = show;
        Self::save(cx);
        cx.refresh_windows();
    }

    /// Whether the theme in use is one of RefMD's own, the default or the
    /// high-contrast theme, which are kept conforming (requirement 2.5): also
    /// while an installed theme is not read yet, and after a start with the
    /// default theme. Other themes are used as they are given.
    pub fn own_theme_in_use(cx: &App) -> bool {
        cx.try_global::<Self>().is_none_or(|appearance| {
            appearance.safe
                || match &appearance.theme {
                    ThemeChoice::Default | ThemeChoice::HighContrast => true,
                    ThemeChoice::Published(_) => false,
                    ThemeChoice::Installed(_) => appearance.in_use().is_none(),
                }
        })
    }

    /// Whether this start uses the default theme to recover from a theme.
    pub fn safe(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|appearance| appearance.safe)
    }

    /// The installed themes.
    pub fn installed(cx: &App) -> Vec<InstalledTheme> {
        cx.try_global::<Self>()
            .map(|appearance| appearance.installed.clone())
            .unwrap_or_default()
    }

    /// The package of the installed theme in use, once read.
    pub fn loaded(cx: &App) -> Option<Rc<ThemePackage>> {
        cx.try_global::<Self>()?.loaded.clone()
    }

    /// The stylesheet of the theme in use, unless the default theme is in
    /// use to recover from a theme.
    pub fn stylesheet(cx: &App) -> Option<Rc<Stylesheet>> {
        let appearance = cx.try_global::<Self>()?;
        let ThemeChoice::Installed(id) = &appearance.theme else {
            return None;
        };
        let loaded = appearance.loaded.as_ref()?;
        if appearance.safe || &loaded.manifest.id != id {
            return None;
        }
        appearance.stylesheet.clone()
    }

    /// Uses `package` as the loaded package: parses its stylesheet, adds its
    /// fonts to the text system, and prepares its images.
    fn set_loaded(package: Option<ThemePackage>, cx: &mut App) {
        let failures = package
            .as_ref()
            .map(|package| register_fonts(package, cx))
            .unwrap_or_default();
        let appearance = cx.default_global::<Self>();
        appearance.stylesheet = package.as_ref().map(|package| {
            let vocabulary = Vocabulary::version(package.manifest.names);
            Rc::new(Stylesheet::parse(
                package.style.as_deref().unwrap_or_default(),
                &vocabulary,
            ))
        });
        appearance.images = package
            .as_ref()
            .map(|package| package.images.iter().filter_map(theme_image).collect())
            .unwrap_or_default();
        appearance.font_failures = failures;
        appearance.loaded = package.map(Rc::new);
        crate::shared::theme_parts::invalidate(cx);
    }

    /// The installed theme in use, with its package, unless the default
    /// theme is in use to recover from a theme.
    fn in_use(&self) -> Option<(&InstalledTheme, &Rc<ThemePackage>)> {
        let ThemeChoice::Installed(id) = &self.theme else {
            return None;
        };
        if self.safe {
            return None;
        }
        let loaded = self
            .loaded
            .as_ref()
            .filter(|loaded| &loaded.manifest.id == id)?;
        let theme = self.installed.iter().find(|theme| &theme.id == id)?;
        Some((theme, loaded))
    }

    /// An image of the theme in use, by its path in the package, such as
    /// `images/back.webp`.
    pub fn image(path: &str, cx: &App) -> Option<Arc<Image>> {
        let appearance = cx.try_global::<Self>()?;
        appearance.in_use()?;
        appearance.images.get(path).cloned()
    }

    /// The fonts of the theme in use that the text system refused.
    pub fn font_failures(cx: &App) -> Vec<String> {
        cx.try_global::<Self>()
            .map(|appearance| appearance.font_failures.clone())
            .unwrap_or_default()
    }

    /// The font families the theme in use brings.
    pub fn font_families(cx: &App) -> BTreeSet<String> {
        cx.try_global::<Self>()
            .and_then(|appearance| appearance.in_use())
            .map(|(_, package)| {
                package
                    .manifest
                    .fonts
                    .iter()
                    .filter_map(|font| font.family.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The settings the theme in use declares, with their values.
    pub fn settings(cx: &App) -> Vec<(Setting, SettingValue)> {
        cx.try_global::<Self>()
            .and_then(|appearance| appearance.in_use())
            .map(|(theme, package)| {
                package
                    .manifest
                    .settings
                    .iter()
                    .map(|setting| (setting.clone(), setting.current(&theme.settings)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Clears the cached stylesheet variables (called when the theme or its
    /// settings change).
    pub(crate) fn invalidate_variables(cx: &App) {
        if let Some(appearance) = cx.try_global::<Self>() {
            *appearance.cached_variables.borrow_mut() = None;
        }
    }

    /// Cached shared stylesheet variables (`Rc<Variables>`) for zero-copy
    /// per-frame access across plugin views and themed parts.
    pub fn variables_rc(cx: &App) -> Rc<Variables> {
        let theme = Theme::global(cx);
        let fp = crate::shared::theme_style::theme_fingerprint(theme);
        if let Some(appearance) = cx.try_global::<Self>() {
            if let Some((cached_fp, cached)) = appearance.cached_variables.borrow().as_ref()
                && *cached_fp == fp
            {
                return cached.clone();
            }
            let settings = appearance
                .in_use()
                .map(|(theme, package)| {
                    theme_settings::variables(&package.manifest.settings, &theme.settings)
                })
                .unwrap_or_default();
            let built = Rc::new(Variables::from_theme(theme).with_settings(settings));
            *appearance.cached_variables.borrow_mut() = Some((fp, built.clone()));
            return built;
        }
        Rc::new(Variables::from_theme(theme))
    }

    /// The variables of stylesheets: the design tokens of the theme in use
    /// and the values of its settings (themes sections 4.1 and 6).
    #[cfg(test)]
    pub fn variables(cx: &App) -> Variables {
        (*Self::variables_rc(cx)).clone()
    }

    /// Changes a setting of an installed theme, or with `None` restores its
    /// default, and keeps the value.
    pub fn set_setting(id: &str, setting: &str, value: Option<SettingValue>, cx: &mut App) {
        let appearance = cx.default_global::<Self>();
        let Some(theme) = appearance.installed.iter_mut().find(|theme| theme.id == id) else {
            return;
        };
        if !theme.settings.is_object() {
            theme.settings = Value::Object(Default::default());
        }
        if let Some(values) = theme.settings.as_object_mut() {
            match value {
                Some(value) => {
                    values.insert(setting.to_owned(), Setting::value_to_json(&value));
                }
                None => {
                    values.remove(setting);
                }
            }
        }
        Self::save(cx);
        crate::shared::theme_parts::invalidate(cx);
        cx.refresh_windows();
    }

    /// Restores every setting of an installed theme to its default.
    pub fn reset_settings(id: &str, cx: &mut App) {
        let appearance = cx.default_global::<Self>();
        if let Some(theme) = appearance.installed.iter_mut().find(|theme| theme.id == id) {
            theme.settings = Value::Object(Default::default());
        }
        Self::save(cx);
        crate::shared::theme_parts::invalidate(cx);
        cx.refresh_windows();
    }

    /// The client's host, for picking and downloading packages.
    pub fn host(cx: &App) -> Rc<dyn AppearanceHost> {
        cx.try_global::<Self>()
            .map(|appearance| appearance.host.clone())
            .unwrap_or_else(|| Rc::new(NoStorage))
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

    /// Registers a callback that receives a JSON snapshot of the user's
    /// synced appearance preferences whenever they change locally.
    pub fn set_sync_callback(callback: Rc<dyn Fn(String)>, cx: &mut App) {
        cx.default_global::<Self>().sync_callback = Some(callback);
    }

    /// Registers a callback that receives the base64-encoded active custom
    /// `.refmd-theme` package (or empty string for built-in themes) whenever
    /// appearance changes locally.
    pub fn set_package_sync_callback(callback: Rc<dyn Fn(String)>, cx: &mut App) {
        cx.default_global::<Self>().package_sync_callback = Some(callback);
    }

    /// Installs a `.refmd-theme` package synchronized from another device
    /// (base64-encoded) without re-triggering outbound sync, then applies
    /// `appearance_json` if provided.
    pub async fn apply_synced_package_and_json(
        package_b64: Option<String>,
        appearance_json: Option<String>,
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
    ) {
        let mut package_updated = false;
        if let Some(raw_b64) = package_b64.as_deref() {
            let trimmed = raw_b64.trim();
            if trimmed.is_empty() {
                cx.update(|cx| {
                    cx.default_global::<Self>().last_synced_package = Some(String::new());
                });
            } else if let Ok(bytes) = <base64ct::Base64 as base64ct::Encoding>::decode_vec(trimmed)
                && bytes.len() <= MAX_SYNCED_THEME_BYTES
            {
                let (package, bytes) = parse_in_background(bytes, cx).await;
                if let Ok(package) = package {
                    let (plan, host) = cx.update(|cx| {
                        (
                            theme_store::plan(&Self::installed(cx), &package, &Source::File),
                            Self::host(cx),
                        )
                    });
                    let package_hash = package.hash.clone();
                    if !matches!(plan, Plan::Unchanged) {
                        if host
                            .write_package(&theme_store::package_name(&package_hash), bytes)
                            .await
                            .is_ok()
                        {
                            cx.update(|cx| {
                                let appearance = cx.default_global::<Self>();
                                let unused = theme_store::apply_plan(
                                    &mut appearance.installed,
                                    &package,
                                    Source::File,
                                    &plan,
                                );
                                if let Some(unused) = unused {
                                    appearance
                                        .host
                                        .remove_package(&theme_store::package_name(&unused));
                                }
                                appearance.last_synced_package = Some(package_hash);
                                Self::set_loaded(Some(package), cx);
                                Self::save_local(cx);
                            });
                            package_updated = true;
                        }
                    } else {
                        cx.update(|cx| {
                            let needs_load = cx.try_global::<Self>().is_none_or(|a| {
                                a.loaded.as_ref().map(|loaded| loaded.hash.as_str())
                                    != Some(package_hash.as_str())
                                    || a.stylesheet.is_none()
                            });
                            cx.default_global::<Self>().last_synced_package = Some(package_hash);
                            if needs_load {
                                Self::set_loaded(Some(package), cx);
                                package_updated = true;
                            }
                        });
                    }
                }
            }
        }
        if let Some(json) = appearance_json {
            let _ = cx.update_window(window, |_, window, cx| {
                Self::apply_synced_json_inner(&json, package_updated, Some(window), cx);
            });
        } else if package_updated {
            let _ = cx.update_window(window, |_, window, cx| {
                Self::apply(Some(window), cx);
            });
        }
    }

    fn apply_synced_json_inner(
        json: &str,
        force_apply: bool,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let Ok(value) = serde_json::from_str::<Value>(json) else {
            if force_apply {
                Self::apply(window, cx);
            }
            return;
        };
        let appearance = cx.default_global::<Self>();
        let mut changed = false;
        if let Some(mode) = value["mode"].as_str().and_then(Mode::from_tag)
            && appearance.mode != mode
        {
            appearance.mode = mode;
            changed = true;
        }
        if let Some(theme) = value["theme"].as_str().map(ThemeChoice::from_tag) {
            let can_use = match &theme {
                ThemeChoice::Installed(id) => appearance.installed.iter().any(|t| &t.id == id),
                ThemeChoice::Default | ThemeChoice::HighContrast | ThemeChoice::Published(_) => {
                    true
                }
            };
            if can_use && appearance.theme != theme {
                appearance.theme = theme;
                appearance.safe = false;
                changed = true;
            }
        }
        if let ThemeChoice::Installed(id) = &appearance.theme
            && let Some(settings @ Value::Object(_)) = value.get("theme_settings")
            && let Some(installed) = appearance.installed.iter_mut().find(|t| &t.id == id)
            && installed.settings != *settings
        {
            installed.settings = settings.clone();
            changed = true;
        }
        if let Some(contrast) = value["enforce_contrast"].as_bool()
            && appearance.enforce_contrast != contrast
        {
            appearance.enforce_contrast = contrast;
            changed = true;
        }
        if let Some(ribbon) = value["show_ribbon"].as_bool()
            && appearance.show_ribbon != ribbon
        {
            appearance.show_ribbon = ribbon;
            changed = true;
        }
        if changed {
            Self::save_local(cx);
        }
        if changed || force_apply {
            Self::apply(window, cx);
        }
    }

    fn save_local(cx: &App) {
        let Some(appearance) = cx.try_global::<Self>() else {
            return;
        };
        let record = json!({
            "mode": appearance.mode.tag(),
            "theme": appearance.theme.tag(),
            "enforce_contrast": appearance.enforce_contrast,
            "show_ribbon": appearance.show_ribbon,
            "installed": appearance
                .installed
                .iter()
                .map(InstalledTheme::to_json)
                .collect::<Vec<_>>(),
        });
        let _ = appearance.host.write(RECORD, record.to_string().as_bytes());
    }

    fn save(cx: &mut App) {
        Self::save_local(cx);
        if !cx.has_global::<Self>() {
            return;
        }
        let (sync_callback, synced_json, pkg_sync) = {
            let appearance = cx.global_mut::<Self>();
            let synced_json = appearance.sync_callback.as_ref().map(|_| {
                let mut synced = json!({
                    "mode": appearance.mode.tag(),
                    "theme": appearance.theme.tag(),
                    "enforce_contrast": appearance.enforce_contrast,
                    "show_ribbon": appearance.show_ribbon,
                });
                if let ThemeChoice::Installed(id) = &appearance.theme
                    && let Some(installed) = appearance.installed.iter().find(|t| &t.id == id)
                {
                    synced["theme_settings"] = installed.settings.clone();
                }
                synced.to_string()
            });
            let sync_callback = appearance.sync_callback.clone();
            let pkg_sync = appearance.package_sync_callback.clone().and_then(|pkg_cb| {
                let (key, file) = match &appearance.theme {
                    ThemeChoice::Installed(id) => {
                        let installed = appearance.installed.iter().find(|t| &t.id == id)?;
                        (
                            installed.hash.clone(),
                            Some(theme_store::package_name(&installed.hash)),
                        )
                    }
                    _ => (String::new(), None),
                };
                if appearance.last_synced_package.as_deref() == Some(key.as_str()) {
                    return None;
                }
                appearance.last_synced_package = Some(key);
                Some((pkg_cb, file, appearance.host.clone()))
            });
            (sync_callback, synced_json, pkg_sync)
        };
        if let (Some(callback), Some(json)) = (sync_callback, synced_json) {
            callback(json);
        }
        if let Some((pkg_cb, file, host)) = pkg_sync {
            match file {
                Some(file) => {
                    cx.spawn(async move |_| {
                        if let Some(bytes) = host.read_package(&file).await
                            && bytes.len() <= MAX_SYNCED_THEME_BYTES
                        {
                            pkg_cb(<base64ct::Base64 as base64ct::Encoding>::encode_string(
                                &bytes,
                            ));
                        }
                    })
                    .detach();
                }
                None => {
                    pkg_cb(String::new());
                }
            }
        }
    }

    /// Applies the choices: the theme's light and dark configurations, then
    /// the mode, light or dark, that the choice or the window's appearance
    /// gives. The contrast guard runs on the result. An installed theme
    /// whose package is not read yet is read first; meanwhile the default
    /// theme is used.
    pub fn apply(window: Option<&mut Window>, cx: &mut App) {
        let (mode, theme, safe) = cx
            .try_global::<Self>()
            .map(|appearance| (appearance.mode, appearance.theme.clone(), appearance.safe))
            .unwrap_or_default();
        let effective = if safe { ThemeChoice::Default } else { theme };
        if let ThemeChoice::Installed(id) = &effective {
            Self::load(id, cx);
        }
        let (light, dark) = configurations(&effective, cx);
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
        crate::shared::theme_parts::invalidate(cx);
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

    /// Reads the package of the installed theme `id`, unless it is read or
    /// being read, and applies the choices again once it is.
    fn load(id: &str, cx: &mut App) {
        let Some(appearance) = cx.try_global::<Self>() else {
            return;
        };
        let Some(theme) = appearance.installed.iter().find(|theme| theme.id == id) else {
            return;
        };
        let hash = theme.hash.clone();
        let current = appearance
            .loaded
            .as_ref()
            .is_some_and(|package| package.hash == hash);
        if current || appearance.loading.as_ref() == Some(&hash) {
            return;
        }
        let read = appearance
            .host
            .read_package(&theme_store::package_name(&hash));
        cx.default_global::<Self>().loading = Some(hash.clone());
        cx.spawn(async move |cx| {
            let bytes = read.await;
            // Reading a package checks its fonts in full: off the main thread.
            let checked_hash = hash.clone();
            let package = cx
                .background_executor()
                .spawn(async move {
                    bytes
                        .as_deref()
                        .and_then(|bytes| theme_package::parse(bytes).ok())
                        .filter(|package| package.hash == checked_hash)
                })
                .await;
            cx.update(|cx| {
                let appearance = cx.default_global::<Self>();
                if appearance.loading.as_ref() == Some(&hash) {
                    appearance.loading = None;
                }
                if let Some(package) = package {
                    Self::set_loaded(Some(package), cx);
                    Self::apply(None, cx);
                }
            });
        })
        .detach();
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

    /// Installs a package from `source`. A package that would replace an
    /// installed theme from another source is installed only with
    /// `replace`. A new theme is put in use.
    pub async fn install(
        bytes: Vec<u8>,
        source: Source,
        replace: bool,
        cx: &mut AsyncApp,
    ) -> Result<Installed, InstallError> {
        if bytes.len() > MAX_PACKAGE {
            return Err(InstallError::Package(PackageError::TooLarge));
        }
        let (package, bytes) = parse_in_background(bytes, cx).await;
        let package = package.map_err(InstallError::Package)?;
        let (plan, host) = cx.update(|cx| {
            (
                theme_store::plan(&Self::installed(cx), &package, &source),
                Self::host(cx),
            )
        });
        let name = package.manifest.name.clone();
        match &plan {
            Plan::Unchanged => return Ok(Installed::Unchanged(name)),
            Plan::Replace { installed } if !replace => {
                return Err(InstallError::Replaces(installed.clone()));
            }
            _ => {}
        }
        host.write_package(&theme_store::package_name(&package.hash), bytes)
            .await
            .map_err(InstallError::Failed)?;
        let id = package.manifest.id.clone();
        cx.update(|cx| {
            let appearance = cx.default_global::<Self>();
            let unused =
                theme_store::apply_plan(&mut appearance.installed, &package, source, &plan);
            if let Some(unused) = unused {
                appearance
                    .host
                    .remove_package(&theme_store::package_name(&unused));
            }
            // A new theme is put in use.
            let in_use =
                plan == Plan::Install || appearance.theme == ThemeChoice::Installed(id.clone());
            Self::set_loaded(in_use.then_some(package), cx);
            if plan == Plan::Install {
                Self::choose_theme(ThemeChoice::Installed(id), None, cx);
            } else {
                Self::save(cx);
                Self::apply(None, cx);
            }
        });
        Ok(match plan {
            Plan::Install => Installed::New(name),
            _ => Installed::Changed(name),
        })
    }

    /// Downloads the package of an installed theme again from its address.
    /// Returns the update to offer, if the package changed and is a valid
    /// update of the theme; installing it is up to the user ([`Self::install`]
    /// with the update's bytes and source).
    pub async fn check_update(
        id: String,
        cx: &mut AsyncApp,
    ) -> Result<Option<Update>, InstallError> {
        let (address, hash, download) = cx.update(|cx| {
            let theme = Self::installed(cx).into_iter().find(|theme| theme.id == id);
            match theme {
                Some(InstalledTheme {
                    source: Source::Address(address),
                    hash,
                    ..
                }) => {
                    let download = Self::host(cx).download(&address, cx);
                    Ok((address, hash, download))
                }
                _ => Err(InstallError::Failed("no address".to_owned())),
            }
        })?;
        let bytes = download.await.map_err(InstallError::Failed)?;
        if theme_package::hash_hex(&bytes) == hash {
            return Ok(None);
        }
        let (package, bytes) = parse_in_background(bytes, cx).await;
        let package = package.map_err(InstallError::Package)?;
        if package.manifest.id != id {
            // The address now serves another theme: not an update.
            return Err(InstallError::Package(PackageError::Manifest(
                "id".to_owned(),
            )));
        }
        Ok(Some(Update {
            version: package.manifest.version,
            source: Source::Address(address),
            bytes,
        }))
    }

    /// Uninstalls a theme: its record, package, and settings. If it was in
    /// use, the default theme takes its place.
    pub fn uninstall(id: &str, cx: &mut App) {
        let appearance = cx.default_global::<Self>();
        let Some(index) = appearance.installed.iter().position(|theme| theme.id == id) else {
            return;
        };
        let theme = appearance.installed.remove(index);
        appearance
            .host
            .remove_package(&theme_store::package_name(&theme.hash));
        let was_loaded = appearance
            .loaded
            .as_ref()
            .is_some_and(|package| package.manifest.id == id);
        if was_loaded {
            Self::set_loaded(None, cx);
        }
        let appearance = cx.default_global::<Self>();
        if appearance.theme == ThemeChoice::Installed(id.to_owned()) {
            appearance.theme = ThemeChoice::Default;
        }
        Self::save(cx);
        Self::apply(None, cx);
    }
}

/// Reads a package on a background thread, since checking its fonts in full
/// takes time; returns the bytes too.
async fn parse_in_background(
    bytes: Vec<u8>,
    cx: &mut AsyncApp,
) -> (Result<ThemePackage, PackageError>, Vec<u8>) {
    cx.background_executor()
        .spawn(async move {
            let package = theme_package::parse(&bytes);
            (package, bytes)
        })
        .await
}

/// The fonts of themes added to the text system this run, by their hash.
/// The text system cannot remove fonts, so a font stays available until the
/// client restarts, and is added once.
#[derive(Default)]
struct RegisteredFonts(HashSet<String>);

impl Global for RegisteredFonts {}

/// Adds the fonts of `package` to the text system (themes section 7), and
/// returns the files it refused.
fn register_fonts(package: &ThemePackage, cx: &mut App) -> Vec<String> {
    let mut failures = Vec::new();
    for file in &package.fonts {
        let hash = theme_package::hash_hex(&file.bytes);
        if cx.default_global::<RegisteredFonts>().0.contains(&hash) {
            continue;
        }
        match crate::shared::late_fonts::add(vec![Cow::Owned(file.bytes.clone())], cx) {
            Ok(()) => {
                cx.default_global::<RegisteredFonts>().0.insert(hash);
            }
            Err(_) => failures.push(file.name.clone()),
        }
    }
    failures
}

/// An image of a package, ready to draw, by its path in the package. Its
/// kind and size were checked when the package was read.
fn theme_image(file: &theme_package::PackageFile) -> Option<(String, Arc<Image>)> {
    let format = match file.name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        _ => return None,
    };
    let image = Arc::new(Image::from_bytes(format, file.bytes.clone()));
    Some((format!("images/{}", file.name), image))
}

/// The record's contents.
struct Record {
    mode: Mode,
    theme: ThemeChoice,
    enforce_contrast: bool,
    show_ribbon: bool,
    installed: Vec<InstalledTheme>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            theme: ThemeChoice::default(),
            enforce_contrast: false,
            show_ribbon: true,
            installed: Vec::new(),
        }
    }
}

/// The user's choices and the installed themes from the record, or the
/// defaults.
fn read_record(host: &dyn AppearanceHost) -> Record {
    let record = host
        .read(RECORD)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(record) = record else {
        return Record::default();
    };
    let installed: Vec<InstalledTheme> = record["installed"]
        .as_array()
        .map(|themes| {
            themes
                .iter()
                .filter_map(InstalledTheme::from_json)
                .collect()
        })
        .unwrap_or_default();
    Record {
        mode: record["mode"]
            .as_str()
            .and_then(Mode::from_tag)
            .unwrap_or_default(),
        theme: record["theme"]
            .as_str()
            .map(ThemeChoice::from_tag)
            .unwrap_or_default(),
        enforce_contrast: record["enforce_contrast"].as_bool().unwrap_or(false),
        show_ribbon: record["show_ribbon"].as_bool().unwrap_or(true),
        installed,
    }
}

/// The light and dark configurations of a theme. A theme that is not
/// available, such as a package that was removed or is still being read,
/// gives the default theme.
fn configurations(theme: &ThemeChoice, cx: &App) -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
    let registry = ThemeRegistry::global(cx);
    let default = (
        Rc::new(theme_builtin::default_light(registry.default_light_theme())),
        Rc::new(theme_builtin::default_dark(registry.default_dark_theme())),
    );
    match theme {
        ThemeChoice::Default => default,
        ThemeChoice::HighContrast => {
            pair(&theme_builtin::high_contrast().themes).unwrap_or(default)
        }
        ThemeChoice::Published(slug) => theme_builtin::find(slug)
            .map(|theme| (Rc::new(theme.light.clone()), Rc::new(theme.dark.clone())))
            .unwrap_or(default),
        ThemeChoice::Installed(id) => Appearance::loaded(cx)
            .filter(|package| &package.manifest.id == id)
            .and_then(|package| pair(&package.themes))
            .unwrap_or(default),
    }
}

/// The first light and the first dark configuration; a single mode is used
/// for both.
pub(crate) fn pair(themes: &[ThemeConfig]) -> Option<(Rc<ThemeConfig>, Rc<ThemeConfig>)> {
    let light = themes.iter().find(|theme| !theme.mode.is_dark());
    let dark = themes.iter().find(|theme| theme.mode.is_dark());
    match (light, dark) {
        (Some(light), Some(dark)) => Some((Rc::new(light.clone()), Rc::new(dark.clone()))),
        (Some(only), None) | (None, Some(only)) => {
            let only = Rc::new(only.clone());
            Some((only.clone(), only))
        }
        (None, None) => None,
    }
}

/// Snapshot of the active theme for publishing a document as a static web page.
#[derive(Clone, Debug)]
pub struct PublicationThemeSnapshot {
    /// Structured JSON tokens sent to the server (`mode`, `light`, `dark`, fonts).
    pub json: Value,
    /// Theme JSON passed to diagram/math plugins when rendering images for the page.
    pub plugin_theme: String,
    /// Background RGB used when rasterizing SVG diagrams to PNG.
    pub diagram_bg: [u8; 3],
}

impl Appearance {
    /// Captures the active theme's light and dark palettes and mode so a
    /// published web page matches the user's current theme.
    pub fn publication_theme_snapshot(cx: &App) -> PublicationThemeSnapshot {
        let mode = Self::mode(cx);
        let choice = Self::theme(cx);
        let name = choice.name(cx).to_string();
        let (light_cfg, dark_cfg) = configurations(&choice, cx);

        let mut light = Theme::default();
        light.apply_config(&light_cfg);
        let mut dark = Theme::default();
        dark.apply_config(&dark_cfg);

        use crate::shared::export_context::{hex_rgb as hex, rgb_u8 as rgb};
        let palette = |t: &Theme| {
            json!({
                "bg": hex(t.background),
                "fg": hex(t.foreground),
                "muted": hex(t.muted_foreground),
                "accent": hex(t.primary),
                "border": hex(t.border),
                "surface": hex(t.secondary),
                "code_bg": hex(t.muted),
                "code_fg": hex(t.foreground),
                "quote_border": hex(t.primary),
            })
        };

        let font_sans = light.font_family.to_string();
        let font_mono = light.mono_font_family.to_string();
        let json = json!({
            "mode": mode.tag(),
            "name": name,
            "light": palette(&light),
            "dark": palette(&dark),
            "font_sans": font_sans,
            "font_mono": font_mono,
        });

        let diagram = if mode == Mode::Dark { &dark } else { &light };
        let plugin_theme = json!({
            "mode": if mode == Mode::Dark { "dark" } else { "light" },
            "colors": {
                "background": hex(diagram.background),
                "foreground": hex(diagram.foreground),
                "muted": hex(diagram.muted_foreground),
                "accent": hex(diagram.primary),
                "border": hex(diagram.border),
                "success": hex(diagram.success),
                "warning": hex(diagram.warning),
                "danger": hex(diagram.danger),
            },
            "fonts": {
                "text": diagram.font_family.to_string(),
                "mono": diagram.mono_font_family.to_string(),
            },
        })
        .to_string();

        PublicationThemeSnapshot {
            json,
            plugin_theme,
            diagram_bg: rgb(diagram.background),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use gpui_kit::component::{ActiveTheme as _, Theme};
    use gpui_kit::{AsyncApp, TestAppContext};

    use crate::shared::theme_package::testing::{archive, manifest};

    /// Each choice is kept as a tag that gives it back; a tag of nothing
    /// known with a dot is an installed theme's identifier.
    #[test]
    fn theme_choices_are_kept_as_tags() {
        for choice in [
            ThemeChoice::Default,
            ThemeChoice::HighContrast,
            ThemeChoice::Published("catppuccin-mocha".into()),
            ThemeChoice::Published("ayu".into()),
            ThemeChoice::Installed("org.example.nord".into()),
        ] {
            assert_eq!(ThemeChoice::from_tag(choice.tag()), choice);
        }
    }
    use super::{
        Appearance, AppearanceHost, InstallError, Installed, Mode, NoStorage, SettingValue,
        ThemeChoice,
    };
    use crate::shared::theme_store::Source;

    #[derive(Default)]
    pub struct MemoryHost(RefCell<HashMap<String, Vec<u8>>>);

    impl AppearanceHost for MemoryHost {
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

        fn download(
            &self,
            address: &str,
            _cx: &mut gpui_kit::App,
        ) -> futures::future::LocalBoxFuture<'static, Result<Vec<u8>, String>> {
            let served = self.0.borrow().get(&format!("download:{address}")).cloned();
            Box::pin(futures::future::ready(
                served.ok_or_else(|| "404".to_owned()),
            ))
        }
    }

    #[gpui_kit::test]
    async fn settings_and_images_of_the_theme_in_use(cx: &mut TestAppContext) {
        let host = Rc::new(MemoryHost::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(host.clone(), false, cx);
        });
        let manifest = manifest("org.example.nord").replacen(
            r#""names": 1,"#,
            r##""names": 1, "settings": [
                {"id": "accent", "label": {"en": "Accent"}, "type": "color", "default": "#5e81ac"},
                {"id": "wide", "label": {"en": "Wide"}, "type": "toggle", "off": "38rem", "on": "60rem", "default": false}
            ],"##,
            1,
        );
        let png = crate::shared::theme_package::testing::png(2, 2);
        let bytes = archive(&[
            ("theme.json", manifest.as_bytes(), false),
            ("images/back.png", &png, false),
        ]);
        let mut async_cx = cx.to_async();
        install(bytes, Source::File, false, &mut async_cx)
            .await
            .unwrap();
        let id = "org.example.nord";
        let value = |cx: &gpui_kit::App, name: &str| {
            let variables = Appearance::variables(cx);
            let stylesheet = crate::shared::theme_style::Stylesheet::parse(
                &format!("tab {{ color: var({name}) }}"),
                &crate::shared::theme_style::Vocabulary::version(1),
            );
            stylesheet
                .style(
                    &[crate::shared::theme_style::Part::new("tab")],
                    false,
                    &variables,
                )
                .color
        };
        cx.update(|cx| {
            let settings = Appearance::settings(cx);
            assert_eq!(settings.len(), 2);
            assert!(value(cx, "--accent").is_some());
            // Design tokens are variables too.
            assert!(value(cx, "--primary-background").is_some());
            Appearance::set_setting(
                id,
                "accent",
                Some(SettingValue::Color("#ff0000".into())),
                cx,
            );
            assert_eq!(
                value(cx, "--accent"),
                crate::shared::theme_values::parse_color("#ff0000")
            );
            assert!(Appearance::image("images/back.png", cx).is_some());
            assert!(Appearance::image("images/missing.png", cx).is_none());
        });
        // The value is kept with the theme.
        cx.update(|cx| Appearance::init(host.clone(), false, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                value(cx, "--accent"),
                crate::shared::theme_values::parse_color("#ff0000")
            );
            Appearance::reset_settings(id, cx);
            assert_eq!(
                value(cx, "--accent"),
                crate::shared::theme_values::parse_color("#5e81ac")
            );
            // In recovery, the theme's images and settings are not used.
            Appearance::use_default_theme(None, cx);
            assert!(Appearance::image("images/back.png", cx).is_none());
            assert!(Appearance::settings(cx).is_empty());
        });
    }

    #[gpui_kit::test]
    async fn updates_are_offered_and_applied_on_request(cx: &mut TestAppContext) {
        let host = Rc::new(MemoryHost::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(host.clone(), false, cx);
        });
        let address = "https://themes.example/nord.refmd-theme".to_owned();
        let source = Source::Address(address.clone());
        let mut async_cx = cx.to_async();
        let first = package("org.example.nord", "1");
        host.write(&format!("download:{address}"), &first).unwrap();
        install(first, source.clone(), false, &mut async_cx)
            .await
            .unwrap();
        let id = "org.example.nord".to_owned();
        // Nothing changed at the address.
        let none = Appearance::check_update(id.clone(), &mut async_cx).await;
        assert!(matches!(none, Ok(None)));
        // A new package is offered, and installed only when asked.
        let second = package("org.example.nord", "2");
        host.write(&format!("download:{address}"), &second).unwrap();
        let update = Appearance::check_update(id.clone(), &mut async_cx)
            .await
            .unwrap()
            .expect("an update");
        let hash = crate::shared::theme_package::hash_hex(&second);
        cx.update(|cx| assert_ne!(Appearance::installed(cx)[0].hash, hash));
        let applied = install(update.bytes, update.source, false, &mut async_cx).await;
        assert_eq!(applied, Ok(Installed::Changed("Nord".into())));
        cx.update(|cx| assert_eq!(Appearance::installed(cx)[0].hash, hash));
        // An address that now serves another theme offers no update.
        let other = package("org.example.other", "3");
        host.write(&format!("download:{address}"), &other).unwrap();
        let refused = Appearance::check_update(id, &mut async_cx).await;
        assert!(matches!(refused, Err(InstallError::Package(_))));
    }

    #[gpui_kit::test]
    fn choices_are_kept_and_applied(cx: &mut TestAppContext) {
        let host = Rc::new(MemoryHost::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(host.clone(), false, cx);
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
            Appearance::init(host.clone(), false, cx);
            assert_eq!(Appearance::mode(cx), Mode::Dark);
            assert_eq!(Appearance::theme(cx), ThemeChoice::HighContrast);
            assert!(cx.theme().mode.is_dark());
            // Starting in recovery uses the default theme but keeps the
            // choice for the next start.
            Appearance::init(host.clone(), true, cx);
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

    fn package(id: &str, comment: &str) -> Vec<u8> {
        let style = format!("/* {comment} */");
        archive(&[
            ("theme.json", manifest(id).as_bytes(), false),
            ("style.css", style.as_bytes(), false),
        ])
    }

    async fn install(
        bytes: Vec<u8>,
        source: Source,
        replace: bool,
        cx: &mut AsyncApp,
    ) -> Result<Installed, InstallError> {
        Appearance::install(bytes, source, replace, cx).await
    }

    #[gpui_kit::test]
    async fn themes_are_installed_used_replaced_and_uninstalled(cx: &mut TestAppContext) {
        let host = Rc::new(MemoryHost::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(host.clone(), false, cx);
            Appearance::choose_mode(Mode::Dark, None, cx);
        });
        let first = package("org.example.nord", "1");
        let mut async_cx = cx.to_async();
        let installed = install(first.clone(), Source::File, false, &mut async_cx).await;
        assert_eq!(installed, Ok(Installed::New("Nord".into())));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                Appearance::theme(cx),
                ThemeChoice::Installed("org.example.nord".into())
            );
            assert_eq!(Theme::global(cx).theme_name().as_ref(), "Nord Dark");
            assert_eq!(Appearance::installed(cx).len(), 1);
            assert!(Appearance::stylesheet(cx).is_some());
        });
        // The package is kept, and a new start reads it back.
        cx.update(|cx| Appearance::init(host.clone(), false, cx));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(Theme::global(cx).theme_name().as_ref(), "Nord Dark"));

        // The same identifier from a file needs the user's agreement.
        let second = package("org.example.nord", "2");
        let refused = install(second.clone(), Source::File, false, &mut async_cx).await;
        assert_eq!(refused, Err(InstallError::Replaces("Nord".into())));
        let replaced = install(second, Source::File, true, &mut async_cx).await;
        assert_eq!(replaced, Ok(Installed::Changed("Nord".into())));
        cx.run_until_parked();
        // Only the new package is kept.
        assert_eq!(
            host.0
                .borrow()
                .keys()
                .filter(|name| name.starts_with("themes/"))
                .count(),
            1
        );

        // An invalid package is refused.
        let invalid = install(b"not a zip".to_vec(), Source::File, false, &mut async_cx).await;
        assert!(matches!(invalid, Err(InstallError::Package(_))));

        cx.update(|cx| {
            Appearance::uninstall("org.example.nord", cx);
            assert_eq!(Appearance::theme(cx), ThemeChoice::Default);
            assert!(Appearance::installed(cx).is_empty());
            assert_eq!(Theme::global(cx).theme_name().as_ref(), "Default Dark");
            assert!(Appearance::stylesheet(cx).is_none());
        });
        assert_eq!(
            host.0
                .borrow()
                .keys()
                .filter(|name| name.starts_with("themes/"))
                .count(),
            0
        );
    }

    #[gpui_kit::test]
    async fn synced_theme_package_and_settings_load_stylesheet_and_avoid_reupload(
        cx: &mut TestAppContext,
    ) {
        let host = Rc::new(MemoryHost::default());
        let handle = cx.add_window(|_, cx| {
            gpui_kit::init(cx);
            Appearance::init(host.clone(), false, cx);
            gpui_kit::Empty
        });
        let synced_jsons = Rc::new(RefCell::new(Vec::<String>::new()));
        let synced_pkgs = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let jsons = synced_jsons.clone();
            let pkgs = synced_pkgs.clone();
            cx.update(|cx| {
                Appearance::set_sync_callback(
                    Rc::new(move |json| jsons.borrow_mut().push(json)),
                    cx,
                );
                Appearance::set_package_sync_callback(
                    Rc::new(move |pkg| pkgs.borrow_mut().push(pkg)),
                    cx,
                );
            });
        }

        let archive_bytes = package("org.example.nord", "synced");
        let b64 = <base64ct::Base64 as base64ct::Encoding>::encode_string(&archive_bytes);
        let appearance_json = serde_json::json!({
            "mode": "dark",
            "theme": "org.example.nord",
            "enforce_contrast": true,
            "show_ribbon": false,
            "theme_settings": { "accent": "#88c0d0" }
        })
        .to_string();

        let mut async_cx = cx.to_async();
        Appearance::apply_synced_package_and_json(
            Some(b64),
            Some(appearance_json),
            handle.into(),
            &mut async_cx,
        )
        .await;
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(Appearance::mode(cx), Mode::Dark);
            assert_eq!(
                Appearance::theme(cx),
                ThemeChoice::Installed("org.example.nord".into())
            );
            assert!(Appearance::enforce_contrast(cx));
            assert!(!Appearance::show_ribbon(cx));
            assert_eq!(Theme::global(cx).theme_name().as_ref(), "Nord Dark");
            assert!(
                Appearance::stylesheet(cx).is_some(),
                "synced custom theme must parse and expose its stylesheet immediately"
            );
            assert_eq!(
                Appearance::installed(cx)[0].settings,
                serde_json::json!({ "accent": "#88c0d0" })
            );
        });
        // Applying synced data must not echo back to outbound sync callbacks.
        assert!(synced_jsons.borrow().is_empty());
        assert!(synced_pkgs.borrow().is_empty());

        // Tweaking a theme setting locally syncs theme_settings without re-uploading the package.
        cx.update(|cx| {
            Appearance::set_setting(
                "org.example.nord",
                "accent",
                Some(SettingValue::Color("#bf616a".into())),
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(synced_jsons.borrow().len(), 1);
        let emitted: serde_json::Value = serde_json::from_str(&synced_jsons.borrow()[0]).unwrap();
        assert_eq!(emitted["theme_settings"]["accent"], "#bf616a");
        assert!(
            synced_pkgs.borrow().is_empty(),
            "same installed theme package should not be re-uploaded on setting tweak"
        );
    }
}
