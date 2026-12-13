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
    ArrowLeft,
    ArrowRight,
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
    CircleQuestionMark,
    CircleX,
    Code,
    Ellipsis,
    EllipsisVertical,
    Hash,
    Heading,
    ChevronsDownUp,
    ChevronsUpDown,
    CircleUser,
    Clock,
    Columns2,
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
    FolderInput,
    FolderPlus,
    Info,
    Italic,
    Keyboard,
    KeyboardOff,
    Lightbulb,
    Link,
    Link2,
    List,
    ListIndentDecrease,
    ListIndentIncrease,
    ListOrdered,
    ListTodo,
    ListTree,
    Menu,
    MessageSquare,
    MessageSquarePlus,
    NotebookPen,
    Palette,
    PanelLeft,
    PanelLeftClose,
    PanelRight,
    Pencil,
    Plus,
    Presentation,
    Puzzle,
    Quote,
    Redo2,
    Reply,
    RotateCcw,
    ScrollText,
    Search,
    Settings,
    Share2,
    Shield,
    SlidersHorizontal,
    SquareKanban,
    SquareTerminal,
    Strikethrough,
    Tags,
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
        }
    }
}
