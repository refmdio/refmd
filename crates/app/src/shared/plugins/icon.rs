//! The icons of plugins' contributions (docs/plugins.md, section 4): one of
//! the few the clients carry, by name, or the plugin's own SVG, which is
//! sanitized as renderers' images are and drawn in the color of the text
//! around it, as the clients' icons are. Plugins' SVG icons are served to
//! GPUI's renderer from memory, by a hash of their markup.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, RwLock};

use gpui_kit::SharedString;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;

/// The largest SVG icon a plugin may give.
pub const MAX_SVG_ICON: usize = 32 * 1024;
/// Maximum number of distinct sanitized SVG icons kept in memory.
const MAX_SVG_ICONS: usize = 256;
/// Maximum total bytes of sanitized SVG icons kept in memory.
const MAX_SVG_ICON_BYTES: usize = 4 * 1024 * 1024;

/// Where plugins' SVG icons are served from.
const PREFIX: &str = "plugin-icons/";

#[derive(Default)]
struct SvgIconStore {
    entries: HashMap<String, Arc<[u8]>>,
    order: VecDeque<String>,
    total_bytes: usize,
}

impl SvgIconStore {
    fn insert(&mut self, path: String, bytes: Arc<[u8]>) {
        if self.entries.contains_key(&path) {
            return;
        }
        let len = bytes.len();
        if len > MAX_SVG_ICON_BYTES {
            return;
        }
        while (self.entries.len() >= MAX_SVG_ICONS
            || self.total_bytes.saturating_add(len) > MAX_SVG_ICON_BYTES)
            && let Some(oldest) = self.order.pop_front()
        {
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.entries.insert(path.clone(), bytes);
        self.order.push_back(path);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

static SVG_ICONS: LazyLock<RwLock<SvgIconStore>> = LazyLock::new(Default::default);

/// Clears all cached plugin SVG icons (on sign-out or account switch).
pub(crate) fn clear_svg_icons() {
    SVG_ICONS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// An icon of a plugin's contribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginIcon {
    Named(IconName),
    /// The asset path of the plugin's own SVG.
    Svg(SharedString),
}

impl PluginIcon {
    /// The icon a manifest gives: a name of the clients' set, or SVG
    /// markup; a puzzle piece for anything else or nothing.
    pub fn parse(value: &serde_json::Value) -> Self {
        let text = value.as_str().unwrap_or_default().trim();
        if text.starts_with("<svg") {
            return register(text).map_or(Self::Named(IconName::Puzzle), Self::Svg);
        }
        Self::Named(named(text).unwrap_or(IconName::Puzzle))
    }

    /// Parses an optional icon value, returning `None` when absent or empty.
    pub fn parse_optional(value: &serde_json::Value) -> Option<Self> {
        let text = value.as_str()?.trim();
        if text.is_empty() {
            return None;
        }
        Some(Self::parse(value))
    }

    pub fn icon(&self) -> Icon {
        match self {
            Self::Named(name) => Icon::new(*name),
            Self::Svg(path) => Icon::default().path(path.clone()),
        }
    }
}

/// The icon of the clients' set with `name`, as Lucide names its icons, such
/// as `calendar`; `kanban` is the set's `square-kanban`.
pub fn named(name: &str) -> Option<IconName> {
    let name = if name == "kanban" {
        "square-kanban"
    } else {
        name
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let path = format!("icons/{name}.svg");
    IconName::ALL
        .iter()
        .copied()
        .find(|icon| icon.path().as_ref() == path)
}

/// Keeps a plugin's SVG icon, sanitized, and returns its path; `None` for
/// markup that is too large or not an image.
fn register(svg: &str) -> Option<SharedString> {
    if svg.len() > MAX_SVG_ICON {
        return None;
    }
    let clean = refmd_plugins::sanitize::sanitize_svg(svg).ok()?;
    let hash = clean.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let path = format!("{PREFIX}{hash:016x}.svg");
    SVG_ICONS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.clone(), Arc::from(clean.into_bytes()));
    Some(path.into())
}

/// A plugin's SVG icon for the clients' asset sources.
pub fn load(path: &str) -> Option<Cow<'static, [u8]>> {
    if !path.starts_with(PREFIX) {
        return None;
    }
    SVG_ICONS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entries
        .get(path)
        .map(|svg| Cow::Owned(svg.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::{PluginIcon, load};
    use gpui_kit::assets::IconName;
    use serde_json::json;

    #[test]
    fn icons_are_names_of_the_clients_set_or_the_plugins_svg() {
        assert_eq!(
            PluginIcon::parse(&json!("notebook-pen")),
            PluginIcon::Named(IconName::NotebookPen)
        );
        assert_eq!(
            PluginIcon::parse(&json!("no-such-icon")),
            PluginIcon::Named(IconName::Puzzle)
        );
        assert_eq!(
            PluginIcon::parse(&json!(null)),
            PluginIcon::Named(IconName::Puzzle)
        );
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>x()</script><circle cx="12" cy="12" r="9" fill="currentColor"/></svg>"#;
        let PluginIcon::Svg(path) = PluginIcon::parse(&json!(svg)) else {
            panic!("an SVG icon");
        };
        let served = String::from_utf8(load(&path).unwrap().into_owned()).unwrap();
        assert!(served.contains("<circle") && !served.contains("script"));
        // Too large, or not an image.
        let large = format!("<svg>{}</svg>", " ".repeat(super::MAX_SVG_ICON));
        assert_eq!(
            PluginIcon::parse(&json!(large)),
            PluginIcon::Named(IconName::Puzzle)
        );
        assert!(load("icons/file.svg").is_none());
        assert_eq!(PluginIcon::parse_optional(&json!("")), None);
        assert_eq!(PluginIcon::parse_optional(&json!(null)), None);
        assert!(PluginIcon::parse_optional(&json!("calendar")).is_some());
    }

    #[test]
    fn svg_icon_store_is_bounded_and_cleared() {
        let mut store = super::SvgIconStore::default();
        let mut first_path = None;
        for i in 0..(super::MAX_SVG_ICONS + 20) {
            let path = format!("{}icon-{i}.svg", super::PREFIX);
            let bytes: std::sync::Arc<[u8]> = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="{}" height="4"/></svg>"#,
                i + 1
            )
            .into_bytes()
            .into();
            if first_path.is_none() {
                first_path = Some(path.clone());
            }
            store.insert(path, bytes);
        }
        assert!(
            !store.entries.contains_key(first_path.as_deref().unwrap()),
            "oldest SVG icon should be evicted past MAX_SVG_ICONS"
        );
        assert_eq!(store.entries.len(), super::MAX_SVG_ICONS);
        store.clear();
        assert!(store.entries.is_empty());
        assert!(store.order.is_empty());
        assert_eq!(store.total_bytes, 0);
    }
}
