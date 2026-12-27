//! Desktop application icon and asset catalog: the application's bundled icons
//! ([`crate::shared::icons::AppIcons`]), plugin view icons, and GPUI Kit's
//! full icon catalog.

use std::borrow::Cow;

use crate::shared::icons::AppIcons;

/// The desktop client's icons: the application's, then GPUI Kit's own set.
pub struct DesktopAssets;

impl gpui_kit::AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(icon) = crate::shared::plugins::icon::load(path) {
            return Ok(Some(icon));
        }
        match AppIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            // The component icons, then the whole catalog, which plugins'
            // views name icons from (plugins, section 5.7).
            None => match gpui_kit::assets::Assets.load(path) {
                Ok(Some(icon)) => Ok(Some(icon)),
                _ => gpui_kit::assets::AllAssets.load(path),
            },
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut names = AppIcons.list(path)?;
        names.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(names)
    }
}
