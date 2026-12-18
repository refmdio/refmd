//! The icons the application draws beyond GPUI Kit's component set, such as
//! the ribbon's commands, the sidebars' views, and the kinds of attachments.
//! Both clients embed them beside their other icons.

#[cfg(not(target_arch = "wasm32"))]
use std::borrow::Cow;

macro_rules! app_icons {
    ($($name:ident),* $(,)?) => {
        gpui_kit::assets::icon_assets!(pub AppIcons, [$($name),*]);

        /// Every icon of [`AppIcons`].
        #[cfg(test)]
        pub const APP_ICONS: &[gpui_kit::assets::IconName] =
            &[$(gpui_kit::assets::IconName::$name),*];
    };
}

app_icons!(
    AlignCenterHorizontal,
    AlignCenterVertical,
    AlignEndHorizontal,
    AlignEndVertical,
    AlignHorizontalDistributeCenter,
    AlignStartHorizontal,
    AlignStartVertical,
    AlignVerticalDistributeCenter,
    Archive,
    ArrowDown,
    ArrowLeft,
    ArrowLeftRight,
    ArrowRight,
    ArrowUp,
    ArrowUpDown,
    Bold,
    Bookmark,
    BookOpen,
    Calendar,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronsDownUp,
    ChevronsUpDown,
    CircleQuestionMark,
    CircleUser,
    CircleX,
    Clock,
    Code,
    Columns2,
    Copy,
    Download,
    Ellipsis,
    EllipsisVertical,
    File,
    FileArchive,
    FileCode,
    FileImage,
    FileMusic,
    FilePlus,
    Files,
    FileSearch,
    FileSpreadsheet,
    FileText,
    FileVideoCamera,
    Focus,
    FolderInput,
    FolderPlus,
    Funnel,
    GalleryVerticalEnd,
    GitBranch,
    Grid2x2,
    Group,
    Hash,
    Heading,
    Inbox,
    Info,
    Italic,
    Keyboard,
    KeyboardOff,
    Layers,
    LayoutGrid,
    Lightbulb,
    Link,
    Link2,
    List,
    ListFilter,
    ListIndentDecrease,
    ListIndentIncrease,
    ListOrdered,
    ListTodo,
    ListTree,
    Lock,
    LockOpen,
    Magnet,
    Maximize2,
    Menu,
    MessageCircle,
    MessageSquare,
    MessageSquarePlus,
    Minus,
    NotebookPen,
    Palette,
    PanelLeft,
    PanelLeftClose,
    PanelRight,
    Paperclip,
    Pencil,
    PenTool,
    Pin,
    Plus,
    Presentation,
    Puzzle,
    Quote,
    Redo2,
    RefreshCw,
    Reply,
    RotateCcw,
    ScrollText,
    Search,
    Send,
    Settings,
    Share2,
    Shield,
    Shuffle,
    SlidersHorizontal,
    Sparkles,
    SquareDashed,
    SquareKanban,
    SquareTerminal,
    StickyNote,
    Strikethrough,
    Table,
    Tag,
    Tags,
    Terminal,
    TextSearch,
    Trash,
    TriangleAlert,
    Undo2,
    User,
    Users,
    X,
);

/// The desktop client's icons: the application's, then GPUI Kit's own set.
#[cfg(not(target_arch = "wasm32"))]
pub struct DesktopAssets;

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;

    /// Every icon of the application is embedded.
    #[test]
    fn the_application_icons_are_embedded() {
        for icon in super::APP_ICONS {
            let path = icon.path();
            assert!(
                super::DesktopAssets.load(&path).unwrap().is_some(),
                "{path}"
            );
            assert!(super::AppIcons.load(&path).unwrap().is_some(), "{path}");
        }
    }

    /// Every Lucide icon referenced by official plugin manifests and templates
    /// must be embedded in `AppIcons` so Web (which has no `AllAssets`
    /// fallback) never renders blank icons.
    #[test]
    fn every_official_plugin_icon_is_embedded_for_web() {
        let plugins_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let icon_attr = regex::Regex::new(r#"<refmd-icon[^>]*\bname="([^"]+)""#).unwrap();
        let manifest_icon = regex::Regex::new(r#""icon"\s*:\s*"([^"]+)""#).unwrap();

        let mut checked = 0usize;
        for entry in std::fs::read_dir(&plugins_root).expect("plugins directory") {
            let dir = entry.expect("plugin dir entry").path();
            if !dir.is_dir() {
                continue;
            }
            let manifest = dir.join("manifest.json");
            if let Ok(text) = std::fs::read_to_string(&manifest) {
                for cap in manifest_icon.captures_iter(&text) {
                    let name = &cap[1];
                    let Some(icon) = crate::shared::plugins::icon::named(name) else {
                        panic!("unknown Lucide icon {name:?} in {}", manifest.display());
                    };
                    let path = icon.path();
                    assert!(
                        super::AppIcons.load(&path).unwrap().is_some(),
                        "icon {name:?} ({path}) from {} is missing from AppIcons (broken on Web)",
                        manifest.display()
                    );
                    checked += 1;
                }
            }
            let templates = dir.join("templates");
            if let Ok(files) = std::fs::read_dir(&templates) {
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("html") {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).expect("read template");
                    for cap in icon_attr.captures_iter(&text) {
                        let name = &cap[1];
                        if name.contains("{{") {
                            continue;
                        }
                        let Some(icon) = crate::shared::plugins::icon::named(name) else {
                            panic!("unknown Lucide icon {name:?} in {}", path.display());
                        };
                        let asset_path = icon.path();
                        assert!(
                            super::AppIcons.load(&asset_path).unwrap().is_some(),
                            "icon {name:?} ({asset_path}) from {} is missing from AppIcons (broken on Web)",
                            path.display()
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 20, "expected to verify official plugin icons");
    }

    /// Every `IconName::*` / `Lucide::*` referenced by application UI code must
    /// be embedded in `AppIcons` or `WebIcons` (`gpui_kit::assets::Assets`) so
    /// Web never renders a blank icon.
    #[test]
    fn every_app_source_icon_is_embedded_for_web() {
        let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let icon_ref = regex::Regex::new(r"\b(?:IconName|Lucide)::([A-Z][A-Za-z0-9]+)\b").unwrap();
        let mut stack = vec![src_root];
        let mut checked = 0usize;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read src dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if file_name == "icons.rs" || file_name == "web.rs" || file_name.contains("test") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("read source file");
                for cap in icon_ref.captures_iter(&text) {
                    let variant = &cap[1];
                    if variant == "ALL" {
                        continue;
                    }
                    let Some(icon) = gpui_kit::assets::IconName::ALL
                        .iter()
                        .copied()
                        .find(|icon| format!("{icon:?}") == variant)
                    else {
                        continue;
                    };
                    let asset_path = icon.path();
                    let in_app = super::AppIcons.load(&asset_path).ok().flatten().is_some();
                    let in_kit = gpui_kit::assets::Assets
                        .load(&asset_path)
                        .ok()
                        .flatten()
                        .is_some();
                    assert!(
                        in_app || in_kit,
                        "icon {variant} ({asset_path}) used in {} is missing from AppIcons (broken on Web)",
                        path.display()
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 50, "expected to verify application icons");
    }
}
