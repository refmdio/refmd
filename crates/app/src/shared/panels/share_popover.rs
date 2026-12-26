//! Sharing a document or folder: a popover under its share button, beside
//! what is shared, rather than a dialog among the settings. It holds the
//! client's sharing panel: the links, a new link, and publishing.

use gpui_kit::component::button::Button;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

/// The width of the popover, in rem.
const WIDTH: f32 = 26.;

/// Thin dialog host wrapping the mobile Share [`AnyView`] so `Workbench` can
/// observe dialog dismissal via `WeakEntity` release without holding a strong
/// cycle through `self.panels.share`.
pub(crate) struct ShareDialogHost {
    content: AnyView,
}

impl Render for ShareDialogHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.content.clone()
    }
}

impl<B: Hooks> Workbench<B> {
    /// Whether the mobile/narrow Share dialog is currently open.
    pub(crate) fn share_dialog_open(&self) -> bool {
        self.share_dialog_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
    }

    /// Opens sharing `document` in a modal panel dialog (used on narrow/mobile
    /// viewports where the desktop header popover trigger is not rendered),
    /// tracking dialog release so `self.panels.share` refreshes while open and
    /// drops immediately on dismissal.
    pub(crate) fn open_share_dialog(
        &mut self,
        document: (ItemId, ItemId),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shell.share_open = false;
        self.shell.share_aside = false;
        self.shell.sharing = None;
        let Some(view) = B::sharing_view(self, document, cx) else {
            return;
        };
        let host = cx.new(|_| ShareDialogHost { content: view });
        self.share_dialog_view = Some(host.downgrade());
        cx.observe_release(&host, |this, _, cx| {
            this.share_dialog_view = None;
            if !this.shell.share_open && !this.shell.share_aside {
                this.panels.share = None;
            }
            cx.notify();
        })
        .detach();
        crate::shared::theme_parts::open_panel_dialog(tr("sharing.page"), host.into(), window, cx);
    }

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
        self.shell.sharing = None;
        if !self.share_dialog_open() {
            self.panels.share = None;
        }
        cx.notify();
    }

    /// Target `(workspace, resource)` whose desktop `share_popover` trigger is
    /// currently mounted, or `None` when no desktop popover trigger is shown.
    pub(crate) fn current_share_popover_target(&self, cx: &App) -> Option<(ItemId, ItemId)> {
        if self.nvim.config_editor.is_some() {
            return None;
        }
        match self.place {
            crate::shared::workbench::Place::Folder(folder) => {
                let workspace = self.workspace?;
                self.documents
                    .iter()
                    .any(|d| d.resource == folder)
                    .then_some((workspace, folder))
            }
            crate::shared::workbench::Place::Graph => None,
            crate::shared::workbench::Place::Nothing => {
                if self.shell.narrow {
                    return None;
                }
                self.editing
                    .layout
                    .active_tab()
                    .and_then(crate::shared::layout::Tab::document)
                    .or_else(|| {
                        self.editor.as_ref().map(|editor| {
                            let editor = editor.read(cx);
                            (editor.workspace(), editor.resource())
                        })
                    })
                    .filter(|(ws, _)| !crate::shared::scratch::is_scratch_workspace(*ws))
            }
        }
    }

    /// Closes the desktop Share popover whenever the displayed document/folder
    /// changes or its trigger is no longer rendered.
    pub(crate) fn sync_share_target(&mut self, cx: &mut Context<Self>) {
        let Some((shared_target, _)) = self.shell.sharing else {
            return;
        };
        if self.current_share_popover_target(cx) != Some(shared_target) {
            self.close_share(cx);
        }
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
