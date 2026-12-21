//! Interactive image lightbox dialog with zoom controls and optional
//! encrypted-attachment download.

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::attachments::fit_image_size;
use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::theme_parts::dialog_part;

/// Interactive image lightbox view with zoom in/out/reset and optional
/// encrypted-attachment download.
struct ImageLightbox {
    image: Arc<Image>,
    natural_size: Option<(f32, f32)>,
    zoom: f32,
    download: Option<(Option<ItemId>, ItemId, String)>,
    focus: FocusHandle,
}

impl ImageLightbox {
    const MIN_ZOOM: f32 = 0.25;
    const MAX_ZOOM: f32 = 4.0;
    const ZOOM_STEP: f32 = 0.25;

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.zoom = ((self.zoom + Self::ZOOM_STEP) * 100.0).round() / 100.0;
        self.zoom = self.zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        cx.notify();
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.zoom = ((self.zoom - Self::ZOOM_STEP) * 100.0).round() / 100.0;
        self.zoom = self.zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        cx.notify();
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom = 1.0;
        cx.notify();
    }
}

impl Focusable for ImageLightbox {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageLightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let canvas_w = (f32::from(viewport.width) - 112.0).clamp(320.0, 980.0);
        let canvas_h = (f32::from(viewport.height) - 210.0).clamp(240.0, 640.0);
        let pct = format!("{}%", (self.zoom * 100.0).round() as u32);
        let can_zoom_out = self.zoom > Self::MIN_ZOOM + 0.01;
        let can_zoom_in = self.zoom < Self::MAX_ZOOM - 0.01;
        let can_reset = (self.zoom - 1.0).abs() > 0.01;

        let mut controls = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("lightbox-zoom-out")
                            .small()
                            .ghost()
                            .icon(gpui_kit::assets::IconName::Minus)
                            .disabled(!can_zoom_out)
                            .accessibility_label(tr("command.zoom_out"))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_out(cx))),
                    )
                    .child(
                        Button::new("lightbox-zoom-reset")
                            .small()
                            .ghost()
                            .label(pct)
                            .accessibility_label(tr("command.reset_zoom"))
                            .on_click(cx.listener(|this, _, _, cx| this.reset_zoom(cx))),
                    )
                    .child(
                        Button::new("lightbox-zoom-in")
                            .small()
                            .ghost()
                            .icon(gpui_kit::assets::IconName::Plus)
                            .disabled(!can_zoom_in)
                            .accessibility_label(tr("command.zoom_in"))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_in(cx))),
                    )
                    .when(can_reset, |this| {
                        this.child(
                            Button::new("lightbox-reset-icon")
                                .small()
                                .ghost()
                                .icon(gpui_kit::assets::IconName::RotateCcw)
                                .accessibility_label(tr("command.reset_zoom"))
                                .on_click(cx.listener(|this, _, _, cx| this.reset_zoom(cx))),
                        )
                    }),
            );

        if let Some((workspace, attachment, file_name)) = self.download.clone() {
            let save_label = tr("attachments.save_as");
            controls = controls.child(
                Button::new("lightbox-download")
                    .small()
                    .outline()
                    .icon(gpui_kit::assets::IconName::Download)
                    .label(save_label.clone())
                    .accessibility_label(format!("{save_label} {file_name}"))
                    .on_click(move |_, window, cx| {
                        crate::shared::attachments::activate(
                            workspace,
                            attachment,
                            Some(file_name.clone()),
                            crate::shared::attachments::Request::Save,
                            window,
                            cx,
                        );
                    }),
            );
        }

        let zoom = self.zoom;
        let scaled_w = (canvas_w - 24.0).max(200.0) * zoom;
        let scaled_h = (canvas_h - 24.0).max(160.0) * zoom;
        let media: AnyElement = match self.natural_size {
            Some((width, height)) if width > 0.0 && height > 0.0 => {
                let (fit_w, fit_h) =
                    fit_image_size(width, height, (canvas_w - 24.0).max(200.0), None, None);
                let (base_w, base_h) = if fit_h > canvas_h - 24.0 && fit_h > 0.0 {
                    let s = ((canvas_h - 24.0).max(160.0)) / fit_h;
                    (fit_w * s, fit_h * s)
                } else {
                    (fit_w, fit_h)
                };
                img(self.image.clone())
                    .w(px(base_w * zoom))
                    .h(px(base_h * zoom))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            }
            _ => img(self.image.clone())
                .w(px(scaled_w))
                .h(px(scaled_h))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        };

        v_flex()
            .id("image-lightbox")
            .test_support()
            .track_focus(&self.focus)
            .w(px(canvas_w))
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "+" | "=" => {
                        this.zoom_in(cx);
                        cx.stop_propagation();
                    }
                    "-" => {
                        this.zoom_out(cx);
                        cx.stop_propagation();
                    }
                    "0" => {
                        this.reset_zoom(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(controls)
            .child(
                div()
                    .id("image-lightbox-canvas")
                    .w_full()
                    .h(px(canvas_h))
                    .overflow_scroll()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted.opacity(0.35))
                    .p_3()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(media),
            )
    }
}

/// Opens a full-size image lightbox dialog with zoom controls and (for
/// encrypted attachments) a direct Download/Save action.
pub(crate) fn open_image_lightbox(
    image: Arc<Image>,
    natural_size: Option<(f32, f32)>,
    title: String,
    download: Option<(Option<ItemId>, ItemId, String)>,
    window: &mut Window,
    cx: &mut App,
) {
    let dialog_w = (f32::from(window.viewport_size().width) - 64.0).clamp(360.0, 1028.0);
    let view = cx.new(|cx| ImageLightbox {
        image,
        natural_size,
        zoom: 1.0,
        download,
        focus: cx.focus_handle(),
    });
    let focus = view.focus_handle(cx);
    window.open_dialog(
        cx,
        dialog_part(move |dialog, _, _| {
            dialog
                .title(title.clone())
                .w(px(dialog_w))
                .child(view.clone())
        }),
    );
    window.focus(&focus, cx);
}
