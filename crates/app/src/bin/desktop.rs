fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(app::open);
}
