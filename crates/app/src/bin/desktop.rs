fn main() {
    let application = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    #[cfg(target_os = "linux")]
    let application = application.with_windowing(app::linux_windowing());
    application.run(app::open);
}
