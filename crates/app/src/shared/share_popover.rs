//! Sharing a document or folder: a popover under its share button, beside
//! what is shared, rather than a dialog among the settings. It holds the
//! client's sharing panel: the links, a new link, and publishing.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::model::ItemId;
use super::workbench::{Hooks, Workbench};
use crate::i18n::tr;

/// The width of the popover, in rem.
const WIDTH: f32 = 26.;

impl<B: Hooks> Workbench<B> {
    /// Opens sharing `document` in the popover under its share button, with
    /// its links as they are now.
    pub fn open_share(&mut self, document: (ItemId, ItemId), cx: &mut Context<Self>) {
        self.shell.sharing = B::sharing_view(self, document, cx).map(|view| (document, view));
        self.shell.share_open = self.shell.sharing.is_some();
        self.shell.share_aside = false;
        cx.notify();
    }

    /// Closes the share popover.
    pub fn close_share(&mut self, cx: &mut Context<Self>) {
        self.shell.share_open = false;
        self.shell.share_aside = false;
        cx.notify();
    }

    /// Sets the share popover aside while a dialog is shown, such as the
    /// confirmation to revoke a link it asked for, and brings it back when
    /// the dialog closes, so that overlays do not stack.
    pub(crate) fn share_around_dialogs(&mut self, window: &mut Window, cx: &mut App) {
        use gpui_kit::component::WindowExt as _;
        let dialog = window.has_active_dialog(cx);
        if self.shell.share_open && dialog {
            self.shell.share_open = false;
            self.shell.share_aside = true;
        } else if self.shell.share_aside && !dialog {
            self.shell.share_aside = false;
            self.shell.share_open = self.shell.sharing.is_some();
        }
    }

    /// The share button of `document`, `trigger`, with the popover it opens,
    /// placed by `anchor` against it.
    pub(crate) fn share_popover(
        &self,
        document: (ItemId, ItemId),
        trigger: Button,
        anchor: Anchor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self
            .shell
            .sharing
            .as_ref()
            .filter(|(shared, _)| *shared == document)
            .map(|(_, view)| view.clone());
        let open = self.shell.share_open && view.is_some();
        let this = cx.entity().downgrade();
        Popover::new("share-popover")
            .anchor(anchor)
            .trigger(trigger)
            .open(open)
            .on_open_change(move |open, _, cx| {
                this.update(cx, |this, cx| match open {
                    true => this.open_share(document, cx),
                    false => this.close_share(cx),
                })
                .ok();
            })
            .content(move |_, window, _| {
                let height = (window.viewport_size().height * 0.8).max(px(240.));
                let width = (window.rem_size() * WIDTH)
                    .min((window.viewport_size().width - px(24.)).max(px(260.)));
                v_flex()
                    .w(width)
                    .max_h(height)
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("sharing.page")),
                    )
                    .child(
                        div()
                            .id("share-content")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(view.clone()),
                    )
            })
            .into_any_element()
    }
}
