#![no_main]

use std::borrow::Cow;
use std::cell::OnceCell;

/// The browser has no font database, so the interface's fonts are bundled:
/// the text face in the two weights the interface uses, and a monospace face
/// for code, keys, and codes to compare.
const IBM_PLEX_SANS: &[u8] = app::LATIN_FONT;
const IBM_PLEX_SANS_SEMIBOLD: &[u8] = include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf");
const IBM_PLEX_MONO: &[u8] = include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf");

// The browser has no bundled icon set: the icons the components and the
// application use are embedded instead of downloaded from a CDN.
gpui_kit::assets::icon_assets!(
    WebIcons,
    [
        ALargeSmall,
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        Asterisk,
        Ban,
        Battery,
        BatteryCharging,
        BatteryFull,
        BatteryLow,
        BatteryMedium,
        BatteryWarning,
        Bell,
        BookOpen,
        Bot,
        Building2,
        Calendar,
        CaseSensitive,
        ChartPie,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronUp,
        ChevronsUpDown,
        CircleAlert,
        CircleCheck,
        CircleUser,
        CircleX,
        Close,
        Copy,
        Cpu,
        Dash,
        Delete,
        Ellipsis,
        EllipsisVertical,
        ExternalLink,
        Eye,
        EyeOff,
        File,
        FileArchive,
        FileCode,
        FileImage,
        FileMusic,
        FileSpreadsheet,
        FileText,
        FileVideoCamera,
        Folder,
        FolderClosed,
        FolderOpen,
        Frame,
        GalleryVerticalEnd,
        Github,
        Globe,
        HardDrive,
        Heart,
        HeartOff,
        Inbox,
        Info,
        Inspector,
        LayoutDashboard,
        Loader,
        LoaderCircle,
        Map,
        Maximize,
        MemoryStick,
        Menu,
        Mic,
        Minimize,
        Minus,
        Moon,
        Network,
        Palette,
        PanelBottom,
        PanelBottomOpen,
        PanelLeft,
        PanelLeftClose,
        PanelLeftOpen,
        PanelRight,
        PanelRightClose,
        PanelRightOpen,
        Pause,
        Play,
        Plus,
        Presentation,
        Redo,
        Redo2,
        RefreshCw,
        Replace,
        ResizeCorner,
        RotateCw,
        Search,
        Settings,
        Settings2,
        SortAscending,
        SortDescending,
        Square,
        SquareTerminal,
        Star,
        StarFill,
        StarOff,
        Sun,
        ThumbsDown,
        ThumbsUp,
        TriangleAlert,
        Undo,
        Undo2,
        User,
        WindowClose,
        WindowMaximize,
        WindowMinimize,
        WindowRestore,
    ]
);

/// The embedded icons, the full on-demand icon catalog for plugins, and the
/// bundled font where GPUI's SVG renderer looks for it to draw diagram text.
struct WebAssets {
    catalog: gpui_kit::assets::AllAssets,
}

impl WebAssets {
    fn new() -> Self {
        Self {
            catalog: gpui_kit::assets::AllAssets::new(""),
        }
    }
}

impl gpui_kit::AssetSource for WebAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path == "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf" {
            return Ok(Some(Cow::Borrowed(IBM_PLEX_SANS)));
        }
        if let Some(icon) = app::shared::plugins::icon::load(path) {
            return Ok(Some(icon));
        }
        if let Some(icon) = app::shared::icons::AppIcons.load(path)? {
            return Ok(Some(icon));
        }
        if let Some(icon) = WebIcons.load(path)? {
            return Ok(Some(icon));
        }
        self.catalog.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut names = app::shared::icons::AppIcons.list(path)?;
        names.extend(WebIcons.list(path)?);
        if let Ok(more) = self.catalog.list(path) {
            names.extend(more);
        }
        Ok(names)
    }
}

thread_local! {
    static APPLICATION: OnceCell<gpui_kit::ApplicationHandle> = const { OnceCell::new() };
}

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_kit::platform::web_init();

    let application = gpui_kit::platform::single_threaded_web()
        .with_assets(WebAssets::new())
        .run_embedded(|cx| {
            cx.text_system()
                .add_fonts(vec![
                    Cow::Borrowed(IBM_PLEX_SANS),
                    Cow::Borrowed(IBM_PLEX_SANS_SEMIBOLD),
                    Cow::Borrowed(IBM_PLEX_MONO),
                ])
                .expect("failed to load the bundled fonts");
            app::open(cx);
        });

    APPLICATION.with(|slot| {
        assert!(
            slot.set(application).is_ok(),
            "the application was already started"
        );
    });
}
