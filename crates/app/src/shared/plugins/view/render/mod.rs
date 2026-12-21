//! Style resolution, flow layout, inline text, links, and container rendering for [`PluginView`].

mod boxed;
mod boxed_events;
mod flow;
mod inline;
mod links;
mod styles;

use gpui_kit::ScrollHandle;

use super::Step;
pub(super) use flow::FlowOpts;

/// Mutable traversal and inherited formatting context threaded through
/// [`PluginView`] rendering helpers.
pub(super) struct RenderCtx<'a> {
    pub(super) steps: &'a mut Vec<Step>,
    pub(super) path: &'a mut Vec<usize>,
    pub(super) font: f32,
    pub(super) pre: bool,
    pub(super) scroll_ctx: Option<&'a ScrollHandle>,
}

impl<'a> RenderCtx<'a> {
    pub(super) fn new(
        steps: &'a mut Vec<Step>,
        path: &'a mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&'a ScrollHandle>,
    ) -> Self {
        Self {
            steps,
            path,
            font,
            pre,
            scroll_ctx,
        }
    }

    pub(super) fn child<'b>(
        &'b mut self,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&'b ScrollHandle>,
    ) -> RenderCtx<'b> {
        RenderCtx {
            steps: self.steps,
            path: self.path,
            font,
            pre,
            scroll_ctx,
        }
    }
}
