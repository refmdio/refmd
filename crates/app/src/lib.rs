use gpui_kit::component::{
    button::{Button, ButtonVariants},
    label::Label,
};
use gpui_kit::*;

pub struct HelloWorld {
    clicks: usize,
}

impl Render for HelloWorld {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Label::new(format!(
                "Hello, World! Clicked {} times.",
                self.clicks
            )))
            .child(
                Button::new("hello")
                    .primary()
                    .label("Click me")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clicks += 1;
                        cx.notify();
                    })),
            )
    }
}

/// Initializes GPUI Kit and opens the application window.
pub fn open(cx: &mut App) {
    init(cx);

    open_window(WindowOptions::default(), cx, |_, cx| {
        cx.new(|_| HelloWorld { clicks: 0 })
    })
    .expect("failed to open the application window");

    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn opens_the_application_window(cx: &mut TestAppContext) {
        cx.update(super::open);
    }
}
