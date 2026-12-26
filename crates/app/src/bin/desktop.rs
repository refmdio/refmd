#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    let application = gpui_kit::application().with_assets(refmd_app::DesktopAssets);
    #[cfg(target_os = "linux")]
    let application = application.with_windowing(refmd_app::linux_windowing());
    application.run(refmd_app::open);
}
