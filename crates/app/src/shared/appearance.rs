//! The interface's appearance (requirements F-APP-1 and F-APP-4, themes
//! sections 1, 8, and 9): light or dark, following the system unless the
//! user chooses, and the theme in use, built in or installed. The choices
//! and the installed themes are kept on the device, apart from any account,
//! so that they apply before sign-in. They are applied to GPUI Kit's theme,
//! after which the contrast guard keeps the result accessible
//! (`shared::contrast`).

use std::rc::Rc;

use futures::future::LocalBoxFuture;
use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry, ThemeSet};
use gpui_kit::*;
use serde_json::{Value, json};

use super::contrast::{self, ContrastReport};
use super::theme_builtin;
use super::theme_package::{self, MAX_PACKAGE, PackageError, ThemePackage};
use super::theme_store::{self, InstalledTheme, Plan, Source};
use super::theme_style::{Stylesheet, Vocabulary};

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
    /// An installed theme, by its identifier (themes section 2).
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

/// The appearance of this device's interface.
pub struct Appearance {
    mode: Mode,
    theme: ThemeChoice,
    /// Started with the default theme to recover from a theme (themes section
    /// 8); the choice is kept and applies again at the next start.
    safe: bool,
    installed: Vec<InstalledTheme>,
    /// The package of the installed theme in use, once read.
    loaded: Option<Rc<ThemePackage>>,
    /// The loaded package's stylesheet, parsed.
    stylesheet: Option<Rc<Stylesheet>>,
    /// The hash of a package being read.
    loading: Option<String>,
    host: Rc<dyn AppearanceHost>,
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
            installed: Vec::new(),
            loaded: None,
            stylesheet: None,
            loading: None,
            host: Rc::new(NoStorage),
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
            installed: record.installed,
            loaded: None,
            stylesheet: None,
            loading: None,
            host,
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

    /// Uses `package` as the loaded package, parsing its stylesheet.
    fn set_loaded(&mut self, package: Option<ThemePackage>) {
        self.stylesheet = package.as_ref().map(|package| {
            let vocabulary = Vocabulary::version(package.manifest.names);
            Rc::new(Stylesheet::parse(
                package.style.as_deref().unwrap_or_default(),
                &vocabulary,
            ))
        });
        self.loaded = package.map(Rc::new);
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

    fn save(cx: &App) {
        let Some(appearance) = cx.try_global::<Self>() else {
            return;
        };
        let record = json!({
            "mode": appearance.mode.tag(),
            "theme": appearance.theme.tag(),
            "installed": appearance
                .installed
                .iter()
                .map(InstalledTheme::to_json)
                .collect::<Vec<_>>(),
        });
        let _ = appearance.host.write(RECORD, record.to_string().as_bytes());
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
            cx.update(|cx| {
                let package = bytes
                    .as_deref()
                    .and_then(|bytes| theme_package::parse(bytes).ok())
                    .filter(|package| package.hash == hash);
                let appearance = cx.default_global::<Self>();
                if appearance.loading.as_ref() == Some(&hash) {
                    appearance.loading = None;
                }
                if let Some(package) = package {
                    appearance.set_loaded(Some(package));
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
        let package = theme_package::parse(&bytes).map_err(InstallError::Package)?;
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
            let in_use = appearance.theme == ThemeChoice::Installed(id.clone());
            appearance.set_loaded(in_use.then_some(package));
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
        let package = theme_package::parse(&bytes).map_err(InstallError::Package)?;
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
        if appearance
            .loaded
            .as_ref()
            .is_some_and(|package| package.manifest.id == id)
        {
            appearance.set_loaded(None);
        }
        if appearance.theme == ThemeChoice::Installed(id.to_owned()) {
            appearance.theme = ThemeChoice::Default;
        }
        Self::save(cx);
        Self::apply(None, cx);
    }
}

/// The record's contents.
#[derive(Default)]
struct Record {
    mode: Mode,
    theme: ThemeChoice,
    installed: Vec<InstalledTheme>,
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
        installed,
    }
}

/// The light and dark configurations of a theme. A theme that is not
/// available, such as a package that was removed or is still being read,
/// gives the default theme.
fn configurations(theme: &ThemeChoice, cx: &App) -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
    let registry = ThemeRegistry::global(cx);
    let default = (
        registry.default_light_theme().clone(),
        registry.default_dark_theme().clone(),
    );
    match theme {
        ThemeChoice::Default => default,
        ThemeChoice::HighContrast => {
            pair(&theme_builtin::high_contrast().themes).unwrap_or(default)
        }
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

/// The built-in themes as sets, for listing.
pub fn built_in_sets() -> Vec<ThemeSet> {
    vec![theme_builtin::high_contrast()]
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use gpui_kit::component::{ActiveTheme as _, Theme};
    use gpui_kit::{AsyncApp, TestAppContext};

    use super::super::theme_package::testing::{archive, manifest};
    use super::super::theme_store::Source;
    use super::{
        Appearance, AppearanceHost, InstallError, Installed, Mode, NoStorage, ThemeChoice,
    };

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
        let hash = super::super::theme_package::hash_hex(&second);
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
}
