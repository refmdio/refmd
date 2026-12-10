#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    let application = gpui_kit::application().with_assets(app::shared::icons::DesktopAssets);
    #[cfg(target_os = "linux")]
    let application = application.with_windowing(app::linux_windowing());
    application.run(app::open);
}
