//! Drawing what themes set (themes section 7): the background images of
//! areas, behind their content. The images were checked when the package was
//! read, before anything decodes them.

use gpui_kit::*;

use crate::shared::appearance::Appearance;
use crate::shared::theme_values::{Background, ImageFit};

/// The areas whose background can be an image.
pub const IMAGE_AREAS: [&str; 4] = ["window", "sidebar", "editor", "content"];

/// The most tiles of a repeated image; past it, the image covers the area.
const MAX_TILES: usize = 1024;

/// The layer that draws the image background of `area`, to be placed first
/// in the area, which must be relatively positioned; `None` when the
/// background is not an image, the area cannot have one, or the image is not
/// in the theme in use.
pub fn background_layer(
    area: &str,
    background: &Background,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let Background::Image { path, fit } = background else {
        return None;
    };
    if !IMAGE_AREAS.contains(&area) {
        return None;
    }
    let image = Appearance::image(path, cx)?;
    let layer = div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .overflow_hidden();
    let covering = |fit: ObjectFit| {
        img(ImageSource::Image(image.clone()))
            .size_full()
            .object_fit(fit)
            .into_any_element()
    };
    let element = match fit {
        ImageFit::Cover => covering(ObjectFit::Cover),
        ImageFit::Contain => covering(ObjectFit::Contain),
        ImageFit::Repeat => {
            let tiles = refmd_plugins::sanitize::raster_size(&image.bytes).and_then(|size| {
                let viewport = window.viewport_size();
                let width = size.width as f32;
                let height = size.height as f32;
                let columns = (f32::from(viewport.width) / width).ceil() as usize;
                let rows = (f32::from(viewport.height) / height).ceil() as usize;
                (columns.saturating_mul(rows) <= MAX_TILES)
                    .then_some((columns, rows, width, height))
            });
            match tiles {
                Some((columns, rows, width, height)) => {
                    v_flex_tiles(&image, columns, rows, width, height)
                }
                None => covering(ObjectFit::Cover),
            }
        }
    };
    Some(layer.child(element).into_any_element())
}

/// `rows` rows of `columns` copies of an image at its own size.
fn v_flex_tiles(
    image: &std::sync::Arc<Image>,
    columns: usize,
    rows: usize,
    width: f32,
    height: f32,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .children((0..rows).map(|_| {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .children((0..columns).map(|_| {
                    img(ImageSource::Image(image.clone()))
                        .flex_none()
                        .w(px(width))
                        .h(px(height))
                }))
        }))
        .into_any_element()
}
