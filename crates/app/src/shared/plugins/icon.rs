//! The icons of plugins' contributions (docs/plugins.md, section 4): one of
//! the few the clients carry, by name, or the plugin's own SVG, which is
//! sanitized as renderers' images are and drawn in the color of the text
//! around it, as the clients' icons are. Plugins' SVG icons are served to
//! GPUI's renderer from memory, by a hash of their markup.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use gpui_kit::SharedString;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;

/// The largest SVG icon a plugin may give.
pub const MAX_SVG_ICON: usize = 32 * 1024;

/// Where plugins' SVG icons are served from.
const PREFIX: &str = "plugin-icons/";

static SVG_ICONS: LazyLock<RwLock<HashMap<String, Arc<[u8]>>>> = LazyLock::new(Default::default);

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
        Self::Named(match text {
            "notebook-pen" => IconName::NotebookPen,
            "calendar" => IconName::Calendar,
            "kanban" => IconName::SquareKanban,
            "list-todo" => IconName::ListTodo,
            "file-text" => IconName::FileText,
            "clock" => IconName::Clock,
            "tags" => IconName::Tags,
            "link" => IconName::Link,
            "message-square" => IconName::MessageSquare,
            "list-tree" => IconName::ListTree,
            _ => IconName::Puzzle,
        })
    }

    pub fn icon(&self) -> Icon {
        match self {
            Self::Named(name) => Icon::new(*name),
            Self::Svg(path) => Icon::default().path(path.clone()),
        }
    }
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
        .entry(path.clone())
        .or_insert_with(|| Arc::from(clean.into_bytes()));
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
    }
}
