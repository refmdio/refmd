//! Style resolution, flow layout, inline text, links, and container rendering for [`PluginView`].

use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{Dragged, InteractiveStyles, PluginView, SpanCollector, Step, hash_of, inline_style};
use crate::shared::plugins::markup::{Element, Node};
use crate::shared::theme_parts::refine;
use crate::shared::theme_style::{Part, PartStyle, States};
use crate::shared::theme_values::{Display as CssDisplay, ListStyle};

impl PluginView {
    /// Prepares the per-frame theme/variable snapshot and invalidates the
    /// style memo only when dark mode, contrast enforcement, theme stylesheet,
    /// theme variables, or relevant viewport dimensions (viewport units or
    /// crossed `@media` breakpoints) actually changed.
    pub(super) fn prepare_frame_styles(&self, cx: &App) {
        let dark = cx.theme().mode.is_dark();
        let enforce_contrast = crate::shared::appearance::Appearance::enforce_contrast(cx);
        let size = self.size.get();
        let width_tenths = (size.0 * 10.0).round() as i32;
        let height_tenths = (size.1 * 10.0).round() as i32;
        let theme_sheet =
            crate::shared::appearance::Appearance::stylesheet(cx).filter(|sheet| !sheet.is_empty());
        let theme_ptr = theme_sheet
            .as_ref()
            .map_or(0, |sheet| Rc::as_ptr(sheet) as usize);
        let variables = crate::shared::appearance::Appearance::variables_rc(cx);

        let mut memo = self.style_memo.borrow_mut();
        if memo.initialized
            && memo.dark == dark
            && memo.enforce_contrast == enforce_contrast
            && memo.theme_ptr == theme_ptr
            && Rc::ptr_eq(&memo.variables, &variables)
        {
            if memo.width_tenths == width_tenths && memo.height_tenths == height_tenths {
                return;
            }
            let next_bucket = (
                memo.media_breakpoints.partition_point(|&bp| bp <= size.0),
                memo.media_breakpoints.partition_point(|&bp| bp < size.0),
            );
            memo.width_tenths = width_tenths;
            memo.height_tenths = height_tenths;
            if !memo.uses_viewport_units && memo.breakpoint_bucket == next_bucket {
                return;
            }
            memo.breakpoint_bucket = next_bucket;
            memo.styles.clear();
            memo.interactive.clear();
            return;
        }
        let sheets_changed = !memo.initialized || memo.theme_ptr != theme_ptr;
        memo.initialized = true;
        memo.dark = dark;
        memo.enforce_contrast = enforce_contrast;
        memo.width_tenths = width_tenths;
        memo.height_tenths = height_tenths;
        memo.theme_ptr = theme_ptr;
        memo.variables = variables;
        memo.theme_sheet = theme_sheet;
        memo.styles.clear();
        memo.interactive.clear();
        if sheets_changed {
            let mut attrs = self.default_sheet.selector_attributes();
            let mut uses_vp = self.default_sheet.uses_viewport_units();
            let mut breakpoints = self.default_sheet.media_breakpoints().to_vec();
            if let Some(plugin) = &self.plugin_sheet {
                attrs.extend(plugin.selector_attributes());
                uses_vp |= plugin.uses_viewport_units();
                breakpoints.extend_from_slice(plugin.media_breakpoints());
            }
            if let Some(theme) = &memo.theme_sheet {
                attrs.extend(theme.selector_attributes());
                uses_vp |= theme.uses_viewport_units();
                breakpoints.extend_from_slice(theme.media_breakpoints());
            }
            breakpoints.sort_by(|a, b| a.total_cmp(b));
            breakpoints.dedup_by(|a, b| a.to_bits() == b.to_bits());
            memo.selector_attrs = attrs;
            memo.uses_viewport_units = uses_vp;
            memo.media_breakpoints = breakpoints;
        }
        memo.breakpoint_bucket = (
            memo.media_breakpoints.partition_point(|&bp| bp <= size.0),
            memo.media_breakpoints.partition_point(|&bp| bp < size.0),
        );
    }

    fn steps_cache_key(steps: &[Step], selector_attrs: &std::collections::HashSet<String>) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        steps.len().hash(&mut hasher);
        let last_idx = steps.len().saturating_sub(1);
        for (idx, step) in steps.iter().enumerate() {
            step.tag.hash(&mut hasher);
            step.states.bits().hash(&mut hasher);
            for (name, value) in &step.attributes {
                if name == "class"
                    || (idx == last_idx && name == "style")
                    || selector_attrs.contains(name.as_str())
                {
                    name.hash(&mut hasher);
                    value.hash(&mut hasher);
                }
            }
            0xffu8.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// The style of the last step of `steps`, from the default stylesheet,
    /// the plugin's, the element's `style` attribute, and the theme, with
    /// lengths relative to the font size and the view resolved.
    pub(super) fn style_of(&self, steps: &[Step], font: f32, cx: &App) -> Rc<PartStyle> {
        let size = self.size.get();
        let width_tenths = (size.0 * 10.0).round() as i32;
        let height_tenths = (size.1 * 10.0).round() as i32;
        let enforce_contrast = crate::shared::appearance::Appearance::enforce_contrast(cx);
        let needs_refresh = {
            let memo = self.style_memo.borrow();
            !memo.initialized
                || memo.enforce_contrast != enforce_contrast
                || memo.width_tenths != width_tenths
                || memo.height_tenths != height_tenths
        };
        if needs_refresh {
            self.prepare_frame_styles(cx);
        }
        let key = {
            let memo = self.style_memo.borrow();
            let k = (
                Self::steps_cache_key(steps, &memo.selector_attrs),
                font.to_bits(),
            );
            if let Some(cached) = memo.styles.get(&k) {
                return cached.clone();
            }
            k
        };
        let style = Rc::new(self.compute_style_uncached(steps, font, cx));
        let mut memo = self.style_memo.borrow_mut();
        if memo.styles.len() < 4096 {
            memo.styles.insert(key, style.clone());
        }
        style
    }

    fn compute_style_uncached(&self, steps: &[Step], font: f32, cx: &App) -> PartStyle {
        let memo = self.style_memo.borrow();
        let own = [("id", self.plugin.as_str())];
        let attributes: Vec<Vec<(&str, &str)>> = steps
            .iter()
            .map(|step| {
                step.attributes
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect()
            })
            .collect();
        let mut chain = Vec::with_capacity(steps.len() + 2);
        chain.push(Part::new("window"));
        chain.push(Part::new("plugin-view").attributes(&own));
        for (step, attributes) in steps.iter().zip(&attributes) {
            chain.push(
                Part::new(&step.tag)
                    .states(step.states)
                    .attributes(attributes),
            );
        }
        let dark = memo.dark;
        let size = self.size.get();
        let width = Some(size.0);
        let variables = &memo.variables;
        let parsed_inline = steps.last().and_then(|last| {
            last.attributes
                .iter()
                .find(|(name, _)| name == "style")
                .map(|(_, inline)| inline_style(inline))
        });
        let inline_uses_vp = parsed_inline
            .as_deref()
            .is_some_and(|inline| inline.uses_viewport_units());
        let mut style = match &self.plugin_sheet {
            Some(plugin_sheet) => {
                let mut base = self.default_sheet.style_at(&chain, dark, width, variables);
                base.overlay(&plugin_sheet.style_at_with_inline(
                    &chain,
                    dark,
                    width,
                    variables,
                    parsed_inline.as_deref(),
                ));
                base
            }
            None => self.default_sheet.style_at_with_inline(
                &chain,
                dark,
                width,
                variables,
                parsed_inline.as_deref(),
            ),
        };
        if let Some(theme) = &memo.theme_sheet {
            style.overlay(&theme.style_at(&chain, dark, width, variables));
        }
        drop(memo);
        if inline_uses_vp {
            self.style_memo.borrow_mut().uses_viewport_units = true;
        }
        crate::shared::theme_parts::check_plugin_contrast(&mut style, cx);
        resolve(&mut style, font, size);
        style
    }

    fn interactive_refinements(
        &self,
        steps: &[Step],
        base: &PartStyle,
        font: f32,
        cx: &App,
    ) -> (Option<StyleRefinement>, Option<StyleRefinement>) {
        let size = self.size.get();
        let width_tenths = (size.0 * 10.0).round() as i32;
        let height_tenths = (size.1 * 10.0).round() as i32;
        let enforce_contrast = crate::shared::appearance::Appearance::enforce_contrast(cx);
        let needs_refresh = {
            let memo = self.style_memo.borrow();
            !memo.initialized
                || memo.enforce_contrast != enforce_contrast
                || memo.width_tenths != width_tenths
                || memo.height_tenths != height_tenths
        };
        if needs_refresh {
            self.prepare_frame_styles(cx);
        }
        let (key, may_hover, may_active) = {
            let memo = self.style_memo.borrow();
            let k = (
                Self::steps_cache_key(steps, &memo.selector_attrs),
                font.to_bits(),
            );
            if let Some(cached) = memo.interactive.get(&k) {
                return cached.clone();
            }
            let (may_hover, may_active) = match steps.last() {
                Some(last) => {
                    let attrs: Vec<(&str, &str)> = last
                        .attributes
                        .iter()
                        .map(|(n, v)| (n.as_str(), v.as_str()))
                        .collect();
                    let part = Part::new(&last.tag).states(last.states).attributes(&attrs);
                    let h = self.default_sheet.uses_state_for(States::HOVER, &part)
                        || self
                            .plugin_sheet
                            .as_ref()
                            .is_some_and(|s| s.uses_state_for(States::HOVER, &part))
                        || memo
                            .theme_sheet
                            .as_ref()
                            .is_some_and(|s| s.uses_state_for(States::HOVER, &part));
                    let a = self.default_sheet.uses_state_for(States::ACTIVE, &part)
                        || self
                            .plugin_sheet
                            .as_ref()
                            .is_some_and(|s| s.uses_state_for(States::ACTIVE, &part))
                        || memo
                            .theme_sheet
                            .as_ref()
                            .is_some_and(|s| s.uses_state_for(States::ACTIVE, &part));
                    (h, a)
                }
                None => (false, false),
            };
            (k, may_hover, may_active)
        };
        let hover = may_hover
            .then(|| self.state_refinement(steps, States::HOVER, base, font, cx))
            .flatten();
        let active = may_active
            .then(|| self.state_refinement(steps, States::ACTIVE, base, font, cx))
            .flatten();
        let pair = (hover, active);
        let mut memo = self.style_memo.borrow_mut();
        if memo.interactive.len() < 4096 {
            memo.interactive.insert(key, pair.clone());
        }
        pair
    }

    pub(super) fn focus_handle(&self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(super) fn scroll_handle(&self, id: &str) -> ScrollHandle {
        self.scrolls
            .borrow_mut()
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// The step of an element at `path`, with its structural states computed
    /// in O(1) via [`StructuralIndex`] and `focused_path`.
    pub(super) fn step(&self, element: &Element, path: &[usize], first: bool, last: bool) -> Step {
        let mut states = States::NONE
            .with_if(States::FIRST_CHILD, first)
            .with_if(States::LAST_CHILD, last)
            .with_if(States::EMPTY, element.children.is_empty())
            .with_if(States::DISABLED, element.has("disabled"));
        if let Some(focused) = &self.focused_field {
            let is_focused = element.id() == Some(focused.as_str());
            let focus_within = is_focused
                || self
                    .focused_path
                    .as_deref()
                    .is_some_and(|fp| fp.starts_with(path));
            states = states
                .with_if(States::FOCUS, is_focused)
                .with_if(States::FOCUS_WITHIN, focus_within);
        }
        if let Some(id) = element.id() {
            let checked = self
                .checked
                .get(id)
                .map(|c| c.local)
                .unwrap_or_else(|| element.has("checked"));
            states = states.with_if(States::CHECKED, checked);
        }
        Step {
            tag: element.tag.clone(),
            attributes: element.attributes.clone(),
            states,
        }
    }

    /// Draws `nodes` as the content of a box: blocks one under the other,
    /// and runs of text and inline elements as lines.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flow_with(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.flow_as_with(nodes, steps, path, font, pre, false, scroll_ctx, cx)
    }

    /// Draws the body children of a `<details>` element (skipping `<summary>`)
    /// without cloning nodes or shifting `path` child indices relative to
    /// [`StructuralIndex`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flow_details_body(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.flow_as_inner(nodes, steps, path, font, pre, false, true, scroll_ctx, cx)
    }

    /// Draws `nodes` as the content of a box; in a flex container, each
    /// element is an item of its own, as CSS lays them out.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flow_as_with(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        items: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.flow_as_inner(nodes, steps, path, font, pre, items, false, scroll_ctx, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn flow_as_inner(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        items: bool,
        skip_summary: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let skipped = |node: &Node| {
            matches!(
                node,
                Node::Element(el)
                    if el.tag == "refmd-menu"
                        || el.has("popover")
                        || (skip_summary && el.tag == "summary")
            )
        };
        let count = nodes
            .iter()
            .filter(|node| matches!(node, Node::Element(_)) && !skipped(node))
            .count();
        if items {
            let mut position: usize = 0;
            let mut li_ordinal: usize = 0;
            let mut out = Vec::new();
            for (child_idx, node) in nodes.iter().enumerate() {
                if skipped(node) {
                    continue;
                }
                match node {
                    Node::Element(element) => {
                        let ordinal = if element.tag == "li" {
                            li_ordinal += 1;
                            li_ordinal
                        } else {
                            0
                        };
                        path.push(child_idx);
                        out.push(self.element_with(
                            element,
                            steps,
                            path,
                            font,
                            pre,
                            position == 0,
                            position.saturating_add(1) == count,
                            ordinal,
                            scroll_ctx,
                            cx,
                        ));
                        path.pop();
                        position += 1;
                    }
                    Node::Text(text) => {
                        let text = if pre { text.clone() } else { collapse(text) };
                        if !text.trim().is_empty() {
                            out.push(
                                div()
                                    .child(SharedString::from(text.trim().to_owned()))
                                    .into_any_element(),
                            );
                        }
                    }
                }
            }
            return out;
        }
        let mut out = Vec::new();
        let mut run: Vec<(usize, usize, &Node)> = Vec::new();
        let mut position = 0usize;
        let mut li_ordinal = 0usize;
        for (child_idx, node) in nodes.iter().enumerate() {
            if skipped(node) {
                continue;
            }
            let elem_pos = if matches!(node, Node::Element(_)) {
                let p = position;
                position += 1;
                p
            } else {
                usize::MAX
            };
            let block = match node {
                Node::Element(element) => {
                    path.push(child_idx);
                    let step = self.step(
                        element,
                        path,
                        elem_pos == 0,
                        elem_pos.saturating_add(1) == count,
                    );
                    steps.push(step);
                    let style = self.style_of(steps, font, cx);
                    steps.pop();
                    path.pop();
                    style.display.is_some() && is_block(element, &style)
                        || is_block_tag(&element.tag) && style.display != Some(CssDisplay::None)
                }
                Node::Text(_) => false,
            };
            if block {
                if !run.is_empty() {
                    out.extend(self.line_with(&run, steps, path, font, pre, count, scroll_ctx, cx));
                    run.clear();
                }
                if let Node::Element(element) = node {
                    let ordinal = if element.tag == "li" {
                        li_ordinal += 1;
                        li_ordinal
                    } else {
                        0
                    };
                    path.push(child_idx);
                    out.push(self.element_with(
                        element,
                        steps,
                        path,
                        font,
                        pre,
                        elem_pos == 0,
                        elem_pos.saturating_add(1) == count,
                        ordinal,
                        scroll_ctx,
                        cx,
                    ));
                    path.pop();
                }
            } else {
                run.push((child_idx, elem_pos, node));
            }
        }
        if !run.is_empty() {
            out.extend(self.line_with(&run, steps, path, font, pre, count, scroll_ctx, cx));
        }
        out
    }

    /// Draws a run of text and inline elements: as one text with styled
    /// spans where its elements are only styled text, or else as a row
    /// that wraps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn line_with(
        &self,
        run: &[(usize, usize, &Node)],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        count: usize,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let textual = run.iter().all(|(child_idx, _, node)| match node {
            Node::Text(_) => true,
            Node::Element(element) => {
                path.push(*child_idx);
                let ok = self.is_styled_text_with(element, steps, path, font, cx);
                path.pop();
                ok
            }
        });
        if textual {
            let mut collector = SpanCollector::default();
            for (child_idx, position, node) in run {
                path.push(*child_idx);
                self.collect_spans_with(
                    node,
                    steps,
                    path,
                    font,
                    *position == 0,
                    position.saturating_add(1) == count,
                    &mut collector,
                    cx,
                );
                path.pop();
            }
            let SpanCollector {
                text: raw_text,
                spans,
                clicks,
            } = collector;
            let (text, byte_map) = collapse_with_map(&raw_text, pre);
            if text.is_empty() {
                return None;
            }
            let spans = remap_ranges(&spans, &byte_map);
            let styled = StyledText::new(SharedString::from(text.clone())).with_highlights(spans);
            if clicks.is_empty() {
                return Some(styled.into_any_element());
            }
            let mut ranges = Vec::with_capacity(clicks.len());
            let mut targets = Vec::with_capacity(clicks.len());
            for (raw_range, target) in clicks {
                if let Some(mapped) = map_range(&raw_range, &byte_map) {
                    ranges.push(mapped);
                    targets.push(target);
                }
            }
            if ranges.is_empty() {
                return Some(styled.into_any_element());
            }
            let view = cx.entity().downgrade();
            return Some(
                InteractiveText::new(
                    SharedString::from(format!(
                        "{}-text-{}-{}",
                        self.id,
                        hash_of(&path),
                        hash_of(&text)
                    )),
                    styled,
                )
                .on_click(ranges, move |index, window, cx| {
                    let Some(target) = targets.get(index).cloned() else {
                        return;
                    };
                    let mods = modifiers_list(&window.modifiers());
                    view.update(cx, |this, cx| {
                        this.activate_link_with_modifiers(&target, mods, window, cx)
                    })
                    .ok();
                })
                .into_any_element(),
            );
        }
        let pieces: Vec<AnyElement> = run
            .iter()
            .filter_map(|(child_idx, position, node)| match node {
                Node::Text(text) => {
                    let text = if pre { text.clone() } else { collapse(text) };
                    (!text.trim().is_empty())
                        .then(|| div().child(SharedString::from(text)).into_any_element())
                }
                Node::Element(element) => {
                    path.push(*child_idx);
                    let drawn = self.element_with(
                        element,
                        steps,
                        path,
                        font,
                        pre,
                        *position == 0,
                        position.saturating_add(1) == count,
                        0,
                        scroll_ctx,
                        cx,
                    );
                    path.pop();
                    Some(drawn)
                }
            })
            .collect();
        (!pieces.is_empty()).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.))
                .children(pieces)
                .into_any_element()
        })
    }

    /// Whether an element is only styled text: an inline element of text,
    /// without boxes of its own.
    pub(super) fn is_styled_text_with(
        &self,
        element: &Element,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        cx: &App,
    ) -> bool {
        if !matches!(
            element.tag.as_str(),
            "span"
                | "strong"
                | "b"
                | "em"
                | "i"
                | "u"
                | "s"
                | "code"
                | "small"
                | "mark"
                | "a"
                | "label"
                | "time"
                | "br"
        ) {
            return false;
        }
        steps.push(self.step(element, path, false, false));
        let style = self.style_of(steps, font, cx);
        let boxed = style.padding.iter().any(Option::is_some)
            || style.border_width.iter().any(Option::is_some)
            || style.border_radius.is_some()
            || style.width.is_some()
            || style.height.is_some()
            || matches!(
                style.display,
                Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
            )
            || element.has("data-drag")
            || element.has("data-context")
            || element.has("data-hover");
        let ok = if boxed {
            false
        } else {
            let child_font = style.font_size.unwrap_or(font);
            element
                .children
                .iter()
                .enumerate()
                .all(|(idx, child)| match child {
                    Node::Text(_) => true,
                    Node::Element(child) => {
                        path.push(idx);
                        let child_ok = self.is_styled_text_with(child, steps, path, child_font, cx);
                        path.pop();
                        child_ok
                    }
                })
        };
        steps.pop();
        ok
    }

    /// Adds the text of `node` to `out`, with a span for each styled
    /// element and a click range for each link or clickable element.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_spans_with(
        &self,
        node: &Node,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        first: bool,
        last: bool,
        out: &mut SpanCollector,
        cx: &App,
    ) {
        match node {
            Node::Text(own) => out.text.push_str(own),
            Node::Element(element) if element.tag == "br" => out.text.push('\n'),
            Node::Element(element) => {
                steps.push(self.step(element, path, first, last));
                let style = self.style_of(steps, font, cx);
                let start = out.text.len();
                let child_font = style.font_size.unwrap_or(font);
                let count = element.children.len();
                for (index, child) in element.children.iter().enumerate() {
                    path.push(index);
                    self.collect_spans_with(
                        child,
                        steps,
                        path,
                        child_font,
                        index == 0,
                        index + 1 == count,
                        out,
                        cx,
                    );
                    path.pop();
                }
                let end = out.text.len();
                out.spans.push((start..end, highlight(&style)));
                let clickable =
                    element.tag == "a" || element.words("data-events").any(|word| word == "click");
                if clickable && start < end {
                    let target = match element.attribute("href") {
                        Some(href) => format!("href:{href}"),
                        None => element.id().unwrap_or_default().to_owned(),
                    };
                    if !target.is_empty() {
                        out.clicks.push((start..end, target));
                    }
                }
                steps.pop();
            }
        }
    }

    /// A link or a clickable span was clicked.
    pub(super) fn activate_link_with_modifiers(
        &mut self,
        target: &str,
        modifiers: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target.strip_prefix("href:") {
            Some(href) => self.follow(href, window, cx),
            None => self.press_with_modifiers(target, modifiers, cx),
        }
    }

    /// Follows a link inside `<refmd-markdown>` (section 5.7, uniform for
    /// preinstalled and third-party plugins):
    /// - `[[wikilink]]`s resolve when [`Self::can_resolve_wikilinks`] holds
    ///   (document-bound views or plugins granted `documents:read`).
    /// - `refmd:` document links open inside RefMD.
    /// - `./attachments/...` links resolve when
    ///   [`Self::can_render_document_attachments`] holds, strictly scoped to
    ///   `self.document`.
    /// - External `http`/`https`/`mailto` links follow the standard full-URL
    ///   confirmation dialog in document-bound views
    ///   ([`Self::can_open_markdown_external_links`]); non-document views
    ///   (dialogs, headers, status bars) remain strictly confined to granted
    ///   `Capability::Network(origin)` origins via [`Self::follow`] (C11).
    pub(super) fn follow_markdown(
        &mut self,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_resolve_wikilinks()
            && let Some(encoded) = href.strip_prefix(WIKILINK_LINK)
        {
            let target = unmark(encoded);
            crate::shared::links::activate_wikilink(&target, window, cx);
            return;
        }
        if let Some(document) = href.strip_prefix("refmd:")
            && let Some((workspace, item)) = crate::shared::plugins::parse_document_id(document)
        {
            crate::shared::links::activate(
                &crate::shared::links::document_link(workspace, item),
                window,
                cx,
            );
            return;
        }
        if self.can_render_document_attachments()
            && let crate::shared::links::LinkTarget::Attachment(key) =
                crate::shared::links::classify(href)
        {
            if let Some((workspace, resource)) = self
                .document
                .as_deref()
                .and_then(crate::shared::plugins::parse_document_id)
            {
                crate::shared::attachments::activate_by_key_in(
                    workspace,
                    resource,
                    key,
                    crate::shared::attachments::Request::Choose,
                    window,
                    cx,
                );
            }
            return;
        }
        if self.can_open_markdown_external_links() {
            crate::shared::links::activate(href, window, cx);
        } else {
            self.follow(href, window, cx);
        }
    }

    /// Follows a link's address (section 5.8): a document, or an address of
    /// an origin the plugin was granted, after the user confirms it.
    pub(super) fn follow(&mut self, href: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = href.strip_prefix("refmd:")
            && let Some((workspace, item)) = crate::shared::plugins::parse_document_id(document)
        {
            crate::shared::links::activate(
                &crate::shared::links::document_link(workspace, item),
                window,
                cx,
            );
            return;
        }
        let granted: Vec<url::Origin> = self
            .host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin)
            .map(|installed| {
                installed
                    .grants
                    .0
                    .iter()
                    .filter_map(|grant| match grant {
                        refmd_plugins::capability::Capability::Network(origin) => {
                            url::Url::parse(origin)
                                .ok()
                                .map(|parsed| parsed.origin())
                                .filter(|o| o.is_tuple())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        crate::shared::links::activate_with(
            href,
            move |raw| {
                url::Url::parse(raw)
                    .ok()
                    .map(|parsed| parsed.origin())
                    .filter(|o| o.is_tuple())
                    .is_some_and(|origin| granted.contains(&origin))
            },
            window,
            cx,
        );
    }

    /// Draws an element.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn element_with(
        &self,
        element: &Element,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        parent_font: f32,
        parent_pre: bool,
        first: bool,
        last: bool,
        li_ordinal: usize,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        steps.push(self.step(element, path, first, last));
        let style = self.style_of(steps, parent_font, cx);
        if style.display == Some(CssDisplay::None)
            || element.has("hidden")
            || element.has("popover")
        {
            steps.pop();
            return div().into_any_element();
        }
        let font = style
            .font_size
            .or(style.font_size_em.map(|em| em * parent_font))
            .unwrap_or(parent_font);
        let pre = parent_pre || element.tag == "pre";
        let mut refinement = StyleRefinement::default();
        if style.font_size.is_none() && style.font_size_em.is_some() {
            let mut resolved = (*style).clone();
            resolved.font_size = Some(font);
            refine(&mut refinement, &resolved, cx);
        } else {
            refine(&mut refinement, &style, cx);
        }
        let (hover, active) = self.interactive_refinements(steps, &style, parent_font, cx);
        let element_id = element_id_for(&self.id, element, path);
        let drawn = match element.tag.as_str() {
            "button" => self.button(
                element,
                element_id,
                InteractiveStyles {
                    base: refinement,
                    hover,
                    active,
                },
                steps,
                path,
                font,
                pre,
                scroll_ctx,
                cx,
            ),
            "input" => self.input(element, refinement, cx),
            "textarea" => self.textarea(element, refinement, cx),
            "select" => self.select(element, element_id, refinement, cx),
            "img" => self.image(element, element_id, refinement),
            "svg" => self.inline_svg(element, element_id, refinement),
            "refmd-icon" => {
                let name = element.attribute("name").unwrap_or_default();
                let icon = crate::shared::plugins::icon::PluginIcon::parse(&Value::String(
                    name.to_owned(),
                ))
                .icon();
                let mut wrapper = div().flex().items_center().child(icon);
                wrapper.style().refine(&refinement);
                let label = element.attribute("label").map(str::to_owned);
                wrapper
                    .id(element_id)
                    .when_some(label, |this, label| {
                        this.role(Role::Image).aria_label(label)
                    })
                    .into_any_element()
            }
            "refmd-markdown" => self.markdown(element, element_id, refinement, steps, font, cx),
            "refmd-list" => self.list(element, element_id, refinement, steps, path, font, pre, cx),
            "refmd-timer" | "refmd-clock" => self.clock(element, refinement),
            "refmd-menu" => div().into_any_element(),
            "details" => self.details(
                element, element_id, refinement, steps, path, font, pre, scroll_ctx, cx,
            ),
            "hr" => {
                let mut rule = div().w_full();
                rule.style().refine(&refinement);
                rule.into_any_element()
            }
            _ => self.boxed_with(
                element,
                element_id,
                InteractiveStyles {
                    base: refinement,
                    hover,
                    active,
                },
                steps,
                path,
                font,
                pre,
                &style,
                li_ordinal,
                scroll_ctx,
                cx,
            ),
        };
        steps.pop();
        drawn
    }

    /// The refinement of an element in a state (`:hover`, `:active`), if
    /// the rules give it more than without.
    pub(super) fn state_refinement(
        &self,
        steps: &[Step],
        state: States,
        base: &PartStyle,
        font: f32,
        cx: &App,
    ) -> Option<StyleRefinement> {
        let mut with = steps.to_vec();
        if let Some(last) = with.last_mut() {
            last.states = last.states.with(state);
        }
        let style = self.style_of(&with, font, cx);
        (*style != *base).then(|| {
            let mut refinement = StyleRefinement::default();
            if style.font_size.is_none() && style.font_size_em.is_some() {
                let mut resolved = (*style).clone();
                resolved.font_size = style.font_size_em.map(|em| em * font);
                refine(&mut refinement, &resolved, cx);
            } else {
                refine(&mut refinement, &style, cx);
            }
            refinement
        })
    }

    /// A box: a container element, with its events, dragging, dropping,
    /// context menu, and list marker.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn boxed_with(
        &self,
        element: &Element,
        element_id: ElementId,
        styles: InteractiveStyles,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        style: &PartStyle,
        li_ordinal: usize,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let InteractiveStyles {
            base: refinement,
            hover,
            active,
        } = styles;
        let id = element.id().map(str::to_owned);
        let flex = matches!(style.display, Some(CssDisplay::Flex | CssDisplay::Grid));
        let scroll_x = matches!(
            style.overflow_x,
            Some(crate::shared::theme_values::Overflow::Scroll)
        );
        let scroll_y = matches!(
            style.overflow_y,
            Some(crate::shared::theme_values::Overflow::Scroll)
        );
        let own_scroll = (scroll_y || scroll_x)
            .then(|| id.as_deref().map(|id| self.scroll_handle(id)))
            .flatten();
        let child_scroll = if scroll_y {
            own_scroll.as_ref().or(scroll_ctx)
        } else {
            scroll_ctx
        };
        let mut children = self.flow_as_with(
            &element.children,
            steps,
            path,
            font,
            pre,
            flex,
            child_scroll,
            cx,
        );
        // A list item's marker.
        if element.tag == "li" && steps.len() >= 2 {
            let parent_style = self.style_of(&steps[..steps.len() - 1], font, cx);
            match parent_style.list_style {
                Some(ListStyle::Disc) => children.insert(
                    0,
                    div().flex_none().w(px(14.)).child("•").into_any_element(),
                ),
                Some(ListStyle::Decimal) => {
                    let number = li_ordinal.max(1);
                    children.insert(
                        0,
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .child(format!("{number}."))
                            .into_any_element(),
                    );
                }
                _ => {}
            }
        }
        // The children of a drop target are measured, so that a drop lands
        // among them.
        let mut base = div();
        if let (Some(target), true) = (&id, element.has("data-drop")) {
            let children_bounds = self.drop_children.clone();
            let measured = target.clone();
            base = base.on_children_prepainted(move |bounds, _, _| {
                children_bounds
                    .borrow_mut()
                    .insert(measured.clone(), bounds);
            });
        }
        let mut container = base.id(element_id).test_support();
        if element.tag == "li" && style.display.is_none() {
            container = container.flex().flex_row().gap(px(4.));
        }
        container.style().refine(&refinement);
        if let Some(hover) = hover {
            container = container.hover(move |style| style.refined(hover.clone()));
        }
        if let Some(active) = active {
            container = container.active(move |style| style.refined(active.clone()));
        }
        // Headings and lists are what they are to screen readers.
        container = match element.tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => container.role(Role::Heading),
            "ul" | "ol" => container.role(Role::List),
            "li" => container.role(Role::ListItem),
            _ => container,
        };
        if let Some(role) = element.attribute("role").and_then(role_of) {
            container = container.role(role);
        }
        if let Some(label) = element.attribute("aria-label") {
            container = container.aria_label(SharedString::from(label.to_owned()));
        }
        if let Some(title) = element.attribute("title") {
            let title = SharedString::from(title.to_owned());
            container = container.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(window, cx)
            });
        }
        let events: Vec<String> = element.words("data-events").map(str::to_owned).collect();
        let data_value: Value = element
            .attribute("data-value")
            .map(|v| Value::String(v.to_owned()))
            .unwrap_or(Value::Null);
        // Its content is inside it, before what measures it.
        container = container.children(children);

        // Deferred context menu configuration so drag + drop + visible +
        // context_menu all compose without early returns.
        let mut custom_menu_items: Option<Vec<Option<(String, String)>>> = None;
        let mut lazy_drag_menu: Option<(String, String)> = None;

        // Hover & focus-triggered floating popover (`data-hover="<popover-id>"`).
        if let Some(hover_id) = element
            .attribute("data-hover")
            .filter(|target| self.popover_for(target).is_some())
            .map(str::to_owned)
        {
            let tk = id
                .clone()
                .unwrap_or_else(|| format!("hover:{}", hash_of(&path)));
            let bounds_map = self.trigger_bounds.clone();
            let measured = tk.clone();
            let bounds_read = self.trigger_bounds.clone();
            let tk_hover = tk.clone();
            if let Some(id) = &id {
                let focus = self.focus_handle(id, cx);
                container = container.track_focus(&focus);
            }
            if container.style().position.is_none() {
                container = container.relative();
            }
            container = container
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, _, _| {
                            Self::record_trigger_bounds(&bounds_map, &measured, bounds);
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        let bounds = bounds_read
                            .borrow()
                            .get(&tk_hover)
                            .copied()
                            .unwrap_or_default();
                        this.hovered_popover = Some((hover_id.clone(), tk_hover.clone(), bounds));
                        cx.notify();
                    } else if this
                        .hovered_popover
                        .as_ref()
                        .is_some_and(|(open, _, _)| open == &hover_id)
                    {
                        this.hovered_popover = None;
                        cx.notify();
                    }
                }));
        }

        if let Some(id) = &id {
            // One-shot `scroll` update targeting this element in its real
            // enclosing scroll container (nested `overflow-y: scroll` or root).
            if self.wanted_scroll.as_deref() == Some(id.as_str()) {
                self.scroll_matched_this_frame.set(true);
                if let Some(scroll_handle) = scroll_ctx.cloned() {
                    let view = cx.entity().downgrade();
                    let target_id = id.clone();
                    if container.style().position.is_none() {
                        container = container.relative();
                    }
                    container = container.child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, _, cx| {
                                let container_bounds = scroll_handle.bounds();
                                let current = scroll_handle.offset();
                                let delta_y = bounds.origin.y - container_bounds.origin.y;
                                let next_y = (current.y - delta_y).min(px(0.));
                                scroll_handle.set_offset(point(current.x, next_y));
                                let target_id = target_id.clone();
                                view.update(cx, |this, cx| {
                                    if this.wanted_scroll.as_deref() == Some(target_id.as_str()) {
                                        this.wanted_scroll = None;
                                        cx.notify();
                                    }
                                })
                                .ok();
                            },
                        )
                        .absolute()
                        .size_full(),
                    );
                } else {
                    // No scrollable ancestor is attached (e.g. non-`fills` dialog
                    // or unscrollable pane); mark unmatched so `render()` clears it.
                    self.scroll_matched_this_frame.set(false);
                }
            }
            // Scrolling (x, y, or both), kept by identifier.
            if let Some(handle) = own_scroll {
                if scroll_x && scroll_y {
                    container = container.overflow_scroll().track_scroll(&handle);
                } else if scroll_y {
                    container = container.overflow_y_scroll().track_scroll(&handle);
                } else if scroll_x {
                    container = container.overflow_x_scroll().track_scroll(&handle);
                }
            }
            let clickable = events.iter().any(|event| event == "click") || element.tag == "summary";
            if clickable {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                let keyed = id.clone();
                let click_val = data_value.clone();
                let key_val = data_value.clone();
                container = container
                    .track_focus(&focus)
                    .when(element.attribute("role").is_none(), |this| {
                        this.role(Role::Button)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.event_with_modifiers(
                            &target,
                            "click",
                            click_val.clone(),
                            modifiers_list(&event.modifiers()),
                            cx,
                        );
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.event_with_modifiers(
                                &keyed,
                                "click",
                                key_val.clone(),
                                modifiers_list(&event.keystroke.modifiers),
                                cx,
                            );
                            cx.stop_propagation();
                        }
                    }));
            }
            if events.iter().any(|event| event == "dblclick") {
                let target = id.clone();
                let dbl_val = data_value.clone();
                container =
                    container.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            this.event_with_modifiers(
                                &target,
                                "dblclick",
                                dbl_val.clone(),
                                modifiers_list(&event.modifiers()),
                                cx,
                            );
                        }
                    }));
            }
            // Generic element-local pointer, resize, and wheel events
            // (`pointerdown`, `pointermove`, `pointerup`, `wheel`, `resize`),
            // usable by any plugin for interactive 2D surfaces, timelines,
            // diagrams, or custom controls.
            let wants_pdown = events.iter().any(|e| e == "pointerdown");
            let wants_pmove = events.iter().any(|e| e == "pointermove");
            let wants_pup = events.iter().any(|e| e == "pointerup");
            let wants_wheel = events.iter().any(|e| e == "wheel");
            let wants_resize = events.iter().any(|e| e == "resize");
            if wants_pdown || wants_pmove || wants_pup || wants_wheel || wants_resize {
                let bounds_map = self.trigger_bounds.clone();
                let measured_id = id.clone();
                let reported_sizes = self.reported_sizes.clone();
                let resize_view = cx.entity().downgrade();
                if container.style().position.is_none() {
                    container = container.relative();
                }
                container = container.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, _, cx| {
                            Self::record_trigger_bounds(&bounds_map, &measured_id, bounds);
                            if wants_resize {
                                let w = f32::from(bounds.size.width);
                                let h = f32::from(bounds.size.height);
                                if w > 1.0 && h > 1.0 {
                                    let rounded = (w.round() as i32, h.round() as i32);
                                    let changed = {
                                        let mut sizes = reported_sizes.borrow_mut();
                                        let prev = sizes.get(&measured_id).copied();
                                        if prev != Some(rounded) {
                                            sizes.insert(measured_id.clone(), rounded);
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if changed {
                                        let target = measured_id.clone();
                                        let view = resize_view.clone();
                                        cx.defer(move |cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.event(
                                                    &target,
                                                    "resize",
                                                    json!({ "width": w, "height": h }),
                                                    cx,
                                                );
                                            });
                                        });
                                    }
                                }
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                );
                let button_name = |button: MouseButton| match button {
                    MouseButton::Left => "left",
                    MouseButton::Right => "right",
                    MouseButton::Middle => "middle",
                    _ => "other",
                };
                if wants_pdown {
                    let focus = self.focus_handle(id, cx);
                    if !clickable {
                        container = container.track_focus(&focus);
                    }
                    for btn in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                        let target = id.clone();
                        let bounds_read = self.trigger_bounds.clone();
                        let val_extra = data_value.clone();
                        let focus_on_down = focus.clone();
                        container = container.on_mouse_down(
                            btn,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                window.focus(&focus_on_down, cx);
                                this.pointer_active = true;
                                let bounds = bounds_read
                                    .borrow()
                                    .get(&target)
                                    .copied()
                                    .unwrap_or_default();
                                let mut payload = json!({
                                    "x": f32::from(event.position.x - bounds.origin.x),
                                    "y": f32::from(event.position.y - bounds.origin.y),
                                    "width": f32::from(bounds.size.width),
                                    "height": f32::from(bounds.size.height),
                                    "button": button_name(event.button),
                                    "click_count": event.click_count,
                                });
                                if !val_extra.is_null() {
                                    payload["value"] = val_extra.clone();
                                }
                                this.event_with_modifiers(
                                    &target,
                                    "pointerdown",
                                    payload,
                                    modifiers_list(&event.modifiers),
                                    cx,
                                );
                                cx.stop_propagation();
                            }),
                        );
                    }
                }
                if wants_pmove {
                    let target = id.clone();
                    let bounds_read = self.trigger_bounds.clone();
                    container = container.on_mouse_move(cx.listener(
                        move |this, event: &MouseMoveEvent, _, cx| {
                            if !this.pointer_active {
                                return;
                            }
                            let bounds = bounds_read
                                .borrow()
                                .get(&target)
                                .copied()
                                .unwrap_or_default();
                            if event.pressed_button.is_none() {
                                this.pointer_active = false;
                                if wants_pup {
                                    let payload = json!({
                                        "x": f32::from(event.position.x - bounds.origin.x),
                                        "y": f32::from(event.position.y - bounds.origin.y),
                                        "width": f32::from(bounds.size.width),
                                        "height": f32::from(bounds.size.height),
                                        "button": "left",
                                    });
                                    this.event_with_modifiers(
                                        &target,
                                        "pointerup",
                                        payload,
                                        modifiers_list(&event.modifiers),
                                        cx,
                                    );
                                }
                                return;
                            }
                            let payload = json!({
                                "x": f32::from(event.position.x - bounds.origin.x),
                                "y": f32::from(event.position.y - bounds.origin.y),
                                "width": f32::from(bounds.size.width),
                                "height": f32::from(bounds.size.height),
                                "button": event.pressed_button.map(button_name),
                            });
                            this.event_with_modifiers(
                                &target,
                                "pointermove",
                                payload,
                                modifiers_list(&event.modifiers),
                                cx,
                            );
                        },
                    ));
                }
                if wants_pup {
                    for btn in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                        let target = id.clone();
                        let bounds_read = self.trigger_bounds.clone();
                        let target_out = id.clone();
                        let bounds_out = self.trigger_bounds.clone();
                        container = container
                            .on_mouse_up(
                                btn,
                                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                                    if !this.pointer_active {
                                        return;
                                    }
                                    this.pointer_active = false;
                                    let bounds = bounds_read
                                        .borrow()
                                        .get(&target)
                                        .copied()
                                        .unwrap_or_default();
                                    let payload = json!({
                                        "x": f32::from(event.position.x - bounds.origin.x),
                                        "y": f32::from(event.position.y - bounds.origin.y),
                                        "width": f32::from(bounds.size.width),
                                        "height": f32::from(bounds.size.height),
                                        "button": button_name(event.button),
                                    });
                                    this.event_with_modifiers(
                                        &target,
                                        "pointerup",
                                        payload,
                                        modifiers_list(&event.modifiers),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_up_out(
                                btn,
                                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                                    if !this.pointer_active {
                                        return;
                                    }
                                    this.pointer_active = false;
                                    let bounds = bounds_out
                                        .borrow()
                                        .get(&target_out)
                                        .copied()
                                        .unwrap_or_default();
                                    let payload = json!({
                                        "x": f32::from(event.position.x - bounds.origin.x),
                                        "y": f32::from(event.position.y - bounds.origin.y),
                                        "width": f32::from(bounds.size.width),
                                        "height": f32::from(bounds.size.height),
                                        "button": button_name(event.button),
                                    });
                                    this.event_with_modifiers(
                                        &target_out,
                                        "pointerup",
                                        payload,
                                        modifiers_list(&event.modifiers),
                                        cx,
                                    );
                                }),
                            );
                    }
                }
                if wants_wheel {
                    let target = id.clone();
                    let bounds_read = self.trigger_bounds.clone();
                    container = container.on_scroll(cx.listener(
                        move |this, event: &ScrollEvent, _, cx| {
                            let bounds = bounds_read
                                .borrow()
                                .get(&target)
                                .copied()
                                .unwrap_or_default();
                            let delta = event.delta.pixel_delta(px(20.));
                            let payload = json!({
                                "x": f32::from(event.position.x - bounds.origin.x),
                                "y": f32::from(event.position.y - bounds.origin.y),
                                "width": f32::from(bounds.size.width),
                                "height": f32::from(bounds.size.height),
                                "dx": f32::from(delta.x),
                                "dy": f32::from(delta.y),
                            });
                            this.event_with_modifiers(
                                &target,
                                "wheel",
                                payload,
                                modifiers_list(&event.modifiers),
                                cx,
                            );
                            cx.stop_propagation();
                        },
                    ));
                }
            }
            // Keys the element asks for, with focus on it or inside it.
            let keys: Vec<String> = element.words("data-keys").map(str::to_owned).collect();
            if !keys.is_empty() {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                container = container.track_focus(&focus).on_key_down(cx.listener(
                    move |this, event: &KeyDownEvent, _, cx| {
                        let pressed = key_name(&event.keystroke);
                        // N20: Never allow any fullscreen plugin view to hijack
                        // Escape and trap the user inside fullscreen.
                        if this.place == "fullscreen" && pressed.eq_ignore_ascii_case("escape") {
                            return;
                        }
                        if keys.iter().any(|key| key.eq_ignore_ascii_case(&pressed)) {
                            this.event_with_modifiers(
                                &target,
                                "key",
                                pressed.into(),
                                modifiers_list(&event.keystroke.modifiers),
                                cx,
                            );
                            cx.stop_propagation();
                        }
                    },
                ));
            }
            // Dragging, and its lazy keyboard/context-menu alternative.
            if element.attribute("draggable") == Some("true")
                && let Some(kind) = element.attribute("data-drag")
            {
                let dragged = Dragged {
                    view: cx.entity_id(),
                    id: id.clone(),
                    kind: kind.to_owned(),
                    label: element
                        .text()
                        .trim()
                        .chars()
                        .take(60)
                        .collect::<String>()
                        .into(),
                };
                container =
                    container.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
                if self.structural_index.drop_kinds.contains(kind) {
                    lazy_drag_menu = Some((kind.to_owned(), id.clone()));
                }
            }
            // Dropping.
            if let Some(kinds) = element.attribute("data-drop") {
                let kinds: Vec<String> =
                    kinds.split_ascii_whitespace().map(str::to_owned).collect();
                let free = kinds.iter().any(|kind| kind == "free");
                let target = id.clone();
                let view_id = cx.entity_id();
                let children_bounds = self.drop_children.clone();
                let target_bounds = self.drop_bounds.clone();
                let measured_target = id.clone();
                let target_bounds_in = self.drop_bounds.clone();
                container = container
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, _, _| {
                                target_bounds_in
                                    .borrow_mut()
                                    .insert(measured_target.clone(), bounds);
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .relative()
                    .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                        if dragged.view != view_id || !kinds.contains(&dragged.kind) {
                            return;
                        }
                        let pointer = window.mouse_position();
                        let value = if free {
                            let origin = target_bounds
                                .borrow()
                                .get(&target)
                                .map_or(point(px(0.), px(0.)), |bounds| bounds.origin);
                            json!({
                                "drag": dragged.id,
                                "x": f32::from(pointer.x - origin.x),
                                "y": f32::from(pointer.y - origin.y),
                            })
                        } else {
                            // Among its children, not what measures it.
                            let own = target_bounds.borrow().get(&target).copied();
                            let index = children_bounds.borrow().get(&target).map_or(0, |bounds| {
                                bounds
                                    .iter()
                                    .filter(|child| {
                                        Some(**child) != own
                                            && child.size.height > px(0.)
                                            && child.center().y < pointer.y
                                    })
                                    .count()
                            });
                            json!({ "drag": dragged.id, "index": index })
                        };
                        this.event_with_modifiers(
                            &target,
                            "drop",
                            value,
                            modifiers_list(&window.modifiers()),
                            cx,
                        );
                    }));
            }
            // A context menu of its own.
            if element.has("data-context")
                && let Some(menu) = element.children.iter().find_map(|child| match child {
                    Node::Element(menu) if menu.tag == "refmd-menu" => Some(menu),
                    _ => None,
                })
            {
                custom_menu_items = Some(menu_items(menu));
            }
            if events.iter().any(|event| event == "visible") {
                let target = id.clone();
                let view = cx.entity().downgrade();
                container = container.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, _, cx| {
                            let target = target.clone();
                            view.update(cx, |this, cx| this.became_visible(&target, cx))
                                .ok();
                        },
                    )
                    .size(px(0.)),
                );
            }
        }
        if custom_menu_items.is_some() || lazy_drag_menu.is_some() {
            let view = cx.entity().downgrade();
            return container
                .context_menu(move |mut popup, _, cx| {
                    if let Some(items) = &custom_menu_items {
                        popup = fill_menu(popup, items, &view);
                    }
                    if let Some((kind, moved)) = &lazy_drag_menu {
                        let destinations = view
                            .read_with(cx, |this, _| this.destinations(kind, moved))
                            .unwrap_or_default();
                        if !destinations.is_empty() {
                            if custom_menu_items.is_some() {
                                popup = popup.separator();
                            }
                            for (target, index, label) in destinations {
                                let view = view.clone();
                                let moved = moved.clone();
                                popup = popup.item(PopupMenuItem::new(label).on_click(
                                    move |_, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.event(
                                                &target,
                                                "drop",
                                                json!({ "drag": moved, "index": index }),
                                                cx,
                                            )
                                        })
                                        .ok();
                                    },
                                ));
                            }
                        }
                    }
                    popup
                })
                .into_any_element();
        }
        container.into_any_element()
    }
}
