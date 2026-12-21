//! Slide-up mobile Ribbon action bottom sheet.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, h_flex, v_flex};

use super::super::*;
use crate::shared::commands::Command;
use crate::shared::shell::{LeftView, MobileSheet, MobileSheetSwipe};

/// Downward drag distance (CSS px) to dismiss the slide-up Ribbon bottom sheet.
const SHEET_DISMISS_THRESHOLD: f32 = 52.;

impl<B: Hooks> Workbench<B> {
    /// Slide-up Ribbon action bottom sheet.
    pub(super) fn render_mobile_ribbon_sheet(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();

        type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
        let row = |id: SharedString, icon: Icon, label: SharedString, on_click: ClickHandler| {
            Button::new(id)
                .ghost()
                .w_full()
                .h(px(48.))
                .px_4()
                .rounded(px(12.))
                .justify_start()
                .child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(icon.with_size(px(20.)).text_color(theme.muted_foreground))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(label),
                        ),
                )
                .on_click(move |ev, window, cx| on_click(ev, window, cx))
                .into_any_element()
        };

        let mut items: Vec<AnyElement> = vec![
            row(
                "mobile-ribbon-go-to".into(),
                Icon::new(Lucide::FileSearch),
                Command::GoToDocument.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::GoToDocument, window, cx);
                })),
            ),
            row(
                "mobile-ribbon-search".into(),
                Icon::new(Lucide::Search),
                tr("shell.search"),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.shell.right_open = false;
                    this.shell.left = LeftView::Search;
                    this.sidebar_open = true;
                    this.search
                        .update(cx, |search, cx| search.focus(window, cx));
                    cx.notify();
                })),
            ),
            row(
                "mobile-ribbon-commands".into(),
                Icon::new(Lucide::SquareTerminal),
                Command::ShowCommands.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::ShowCommands, window, cx);
                })),
            ),
        ];

        if self.features.daily_notes {
            items.push(row(
                "mobile-ribbon-daily-note".into(),
                Icon::new(Lucide::Calendar),
                Command::OpenDailyNote.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::OpenDailyNote, window, cx);
                })),
            ));
        }
        if self.features.temporary_notes && !self.is_guest() {
            items.push(row(
                "mobile-ribbon-temporary-note".into(),
                Icon::new(Lucide::StickyNote),
                Command::NewTemporaryNote.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::NewTemporaryNote, window, cx);
                })),
            ));
        }
        if self.features.templates {
            items.push(row(
                "mobile-ribbon-insert-template".into(),
                Icon::new(Lucide::FileCode),
                Command::InsertTemplate.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::InsertTemplate, window, cx);
                })),
            ));
        }
        if self.features.bookmarks {
            items.push(row(
                "mobile-ribbon-bookmarks".into(),
                Icon::new(Lucide::Bookmark),
                tr("features.bookmarks"),
                Box::new(cx.listener(|this, _, _, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.shell.right_open = false;
                    this.shell.left = LeftView::Bookmarks;
                    this.sidebar_open = true;
                    cx.notify();
                })),
            ));
        }

        for command in self
            .plugin_commands()
            .into_iter()
            .filter(|command| command.ribbon)
        {
            let id: SharedString =
                format!("mobile-ribbon-plugin-{}-{}", command.plugin, command.id).into();
            let plugin = command.plugin.clone();
            let cmd_id = command.id.clone();
            let label: SharedString = command.title.clone().into();
            items.push(row(
                id,
                command.icon.icon(),
                label,
                Box::new(cx.listener(move |this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_plugin_command(&plugin, &cmd_id, window, cx);
                })),
            ));
        }

        items.push(
            div()
                .w_full()
                .h(px(1.))
                .my_1()
                .bg(theme.border)
                .into_any_element(),
        );
        items.push(row(
            "mobile-ribbon-settings".into(),
            Icon::new(Lucide::Settings),
            tr("shell.settings"),
            Box::new(cx.listener(|this, _, window, cx| {
                this.shell.mobile_sheet = MobileSheet::None;
                this.open_settings(None, window, cx);
            })),
        ));
        items.push(row(
            "mobile-ribbon-shortcuts".into(),
            Icon::new(Lucide::Keyboard),
            Command::KeyboardShortcuts.title().into(),
            Box::new(cx.listener(|this, _, window, cx| {
                this.shell.mobile_sheet = MobileSheet::None;
                this.run_command(Command::KeyboardShortcuts, window, cx);
            })),
        ));

        let sheet_dy = self
            .shell
            .mobile_sheet_swipe
            .map(|s| f32::from(s.current_y - s.start_y).max(0.))
            .unwrap_or(0.);
        let scrim_opacity = 0.32 * (1. - (sheet_dy / 260.).clamp(0., 1.));

        v_flex()
            .id("mobile-ribbon-overlay")
            .test_support()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .justify_end()
            .bg(theme.foreground.opacity(scrim_opacity))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.shell.mobile_sheet_swipe = None;
                    this.shell.mobile_sheet = MobileSheet::None;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("mobile-ribbon-sheet")
                    .w_full()
                    .max_h(px(500.))
                    .when(sheet_dy > 0., |this| this.mb(px(-sheet_dy)))
                    .bg(theme.background)
                    .text_color(theme.foreground)
                    .border_t_1()
                    .border_color(theme.border)
                    .rounded_t(px(20.))
                    .shadow_lg()
                    .pt(px(8.))
                    .pb(inset_bottom + px(12.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.shell.mobile_sheet_swipe = Some(MobileSheetSwipe {
                                start_y: event.position.y,
                                current_y: event.position.y,
                            });
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        let Some(mut swipe) = this.shell.mobile_sheet_swipe else {
                            return;
                        };
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.shell.mobile_sheet_swipe = None;
                            cx.notify();
                            return;
                        }
                        swipe.current_y = event.position.y;
                        this.shell.mobile_sheet_swipe = Some(swipe);
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseUpEvent, _, cx| {
                            let Some(swipe) = this.shell.mobile_sheet_swipe.take() else {
                                return;
                            };
                            if event.position.y - swipe.start_y >= px(SHEET_DISMISS_THRESHOLD) {
                                this.shell.mobile_sheet = MobileSheet::None;
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("mobile-ribbon-handle")
                            .test_support()
                            .w_full()
                            .py_2()
                            .flex()
                            .justify_center()
                            .child(div().w(px(40.)).h(px(4.)).rounded_full().bg(theme.border)),
                    )
                    .child(
                        v_flex()
                            .id("mobile-ribbon-items")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_2()
                            .gap(px(2.))
                            .children(items),
                    ),
            )
            .into_any_element()
    }
}
