//! The web client's shell until its storage worker is available.

use gpui_kit::component::{ActiveTheme as _, label::Label, v_flex};
use gpui_kit::*;

pub struct WebShell;

impl Render for WebShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(Label::new("RefMD"))
            .child(
                Label::new("Signing in from the browser isn't available yet. Use the desktop app.")
                    .text_color(cx.theme().muted_foreground),
            )
    }
}
