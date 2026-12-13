//! Style resolution, flow layout, inline text, links, and container rendering for [`PluginView`].

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{
    DEFAULT_STYLESHEET, Dragged, InteractiveStyles, PluginView, SpanCollector, Step, Within,
    hash_of, sheet,
};
use crate::shared::plugins::markup::{Element, Node};
use crate::shared::theme_parts::refine;
use crate::shared::theme_style::{Part, PartStyle, States};
use crate::shared::theme_values::{Display as CssDisplay, ListStyle};

impl PluginView {
    /// The style of the last step of `steps`, from the default stylesheet,
    /// the plugin's, the element's `style` attribute, and the theme, with
    /// lengths relative to the font size and the view resolved.
    pub(super) fn style_of(&self, steps: &[Step], font: f32, cx: &App) -> PartStyle {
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
        let mut chain = vec![
            Part::new("window"),
            Part::new("plugin-view").attributes(&own),
        ];
        for (step, attributes) in steps.iter().zip(&attributes) {
            chain.push(
                Part::new(&step.tag)
                    .states(step.states)
                    .attributes(attributes),
            );
        }
        let dark = cx.theme().mode.is_dark();
        let width = Some(self.size.get().0);
        let variables = crate::shared::appearance::Appearance::variables(cx);
        let mut style =
            sheet(&self.plugin, DEFAULT_STYLESHEET).style_at(&chain, dark, width, &variables);
        if let Some(text) = self.plugin_style(cx) {
            style.overlay(&sheet(&self.plugin, &text).style_at(&chain, dark, width, &variables));
        }
        if let Some(last) = steps.last()
            && let Some((_, inline)) = last.attributes.iter().find(|(name, _)| name == "style")
        {
            let text = format!("{} {{ {inline} }}", last.tag);
            style.overlay(&sheet(&self.plugin, &text).style_at(&chain, dark, width, &variables));
        }
        if let Some(theme) =
            crate::shared::appearance::Appearance::stylesheet(cx).filter(|sheet| !sheet.is_empty())
        {
            style.overlay(&theme.style_at(&chain, dark, width, &variables));
        }
        crate::shared::theme_parts::check_plugin_contrast(&mut style, cx);
        resolve(&mut style, font, self.size.get());
        style
    }

    pub(super) fn plugin_style(&self, _: &App) -> Option<String> {
        self.host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin)?
            .manifest
            .style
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

    /// The step of an element within `within`, with its structural states.
    pub(super) fn step(&self, element: &Element, first: bool, last: bool, cx: &App) -> Step {
        let mut states = States::NONE
            .with_if(States::FIRST_CHILD, first)
            .with_if(States::LAST_CHILD, last)
            .with_if(States::EMPTY, element.children.is_empty())
            .with_if(States::DISABLED, element.has("disabled"));
        if let Some(focused) = &self.focused_field {
            states = states
                .with_if(States::FOCUS, element.id() == Some(focused.as_str()))
                .with_if(
                    States::FOCUS_WITHIN,
                    element.id() == Some(focused.as_str()) || holds(element, focused),
                );
        }
        if let Some(id) = element.id() {
            let checked = self
                .checked
                .get(id)
                .copied()
                .unwrap_or_else(|| element.has("checked"));
            states = states.with_if(States::CHECKED, checked);
            let _ = cx;
        }
        Step {
            tag: element.tag.clone(),
            attributes: element.attributes.clone(),
            states,
        }
    }

    /// Draws `nodes` as the content of a box: blocks one under the other,
    /// and runs of text and inline elements as lines.
    pub(super) fn flow(
        &self,
        nodes: &[Node],
        within: &Within,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.flow_as(nodes, within, false, cx)
    }

    /// Draws `nodes` as the content of a box; in a flex container, each
    /// element is an item of its own, as CSS lays them out.
    pub(super) fn flow_as(
        &self,
        nodes: &[Node],
        within: &Within,
        items: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if items {
            let count = nodes
                .iter()
                .filter(|node| matches!(node, Node::Element(_)))
                .count();
            let mut position: usize = 0;
            let mut out = Vec::new();
            for node in nodes {
                match node {
                    // A menu shows from the button that opens it.
                    Node::Element(element) if element.tag == "refmd-menu" => {}
                    Node::Element(element) => {
                        out.push(self.element(
                            element,
                            within,
                            position == 0,
                            position.saturating_add(1) == count,
                            cx,
                        ));
                        position += 1;
                    }
                    Node::Text(text) => {
                        let text = if within.pre {
                            text.clone()
                        } else {
                            collapse(text)
                        };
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
        let mut run: Vec<(usize, &Node)> = Vec::new();
        let count = nodes
            .iter()
            .filter(|node| matches!(node, Node::Element(_)))
            .count();
        let mut element_index = 0;
        let mut positions = Vec::new();
        for node in nodes {
            if let Node::Element(_) = node {
                positions.push(element_index);
                element_index += 1;
            } else {
                positions.push(usize::MAX);
            }
        }
        for (node, position) in nodes.iter().zip(positions) {
            if matches!(node, Node::Element(element) if element.tag == "refmd-menu") {
                continue;
            }
            let block = match node {
                Node::Element(element) => {
                    let step = self.step(
                        element,
                        position == 0,
                        position.saturating_add(1) == count,
                        cx,
                    );
                    let mut steps = within.steps.clone();
                    steps.push(step);
                    let style = self.style_of(&steps, within.font, cx);
                    style.display.is_some() && is_block(element, &style)
                        || is_block_tag(&element.tag) && style.display != Some(CssDisplay::None)
                }
                Node::Text(_) => false,
            };
            if block {
                if !run.is_empty() {
                    out.extend(self.line(&run, within, count, cx));
                    run.clear();
                }
                if let Node::Element(element) = node {
                    out.push(self.element(
                        element,
                        within,
                        position == 0,
                        position.saturating_add(1) == count,
                        cx,
                    ));
                }
            } else {
                run.push((position, node));
            }
        }
        if !run.is_empty() {
            out.extend(self.line(&run, within, count, cx));
        }
        out
    }

    /// Draws a run of text and inline elements: as one text with styled
    /// spans where its elements are only styled text, or else as a row
    /// that wraps.
    pub(super) fn line(
        &self,
        run: &[(usize, &Node)],
        within: &Within,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let textual = run.iter().all(|(_, node)| match node {
            Node::Text(_) => true,
            Node::Element(element) => self.is_styled_text(element, within, cx),
        });
        if textual {
            let mut collector = SpanCollector::default();
            for (position, node) in run {
                self.collect_spans(
                    node,
                    within,
                    *position == 0,
                    position.saturating_add(1) == count,
                    &mut collector,
                    cx,
                );
            }
            let SpanCollector {
                text,
                spans,
                clicks,
            } = collector;
            let text = if within.pre { text } else { collapse(&text) };
            let text = if within.pre {
                text
            } else {
                text.trim().to_owned()
            };
            if text.is_empty() {
                return None;
            }
            // Spans were measured before collapsing; map them by content.
            let spans = remap(&spans, &text);
            let styled = StyledText::new(SharedString::from(text.clone())).with_highlights(spans);
            if clicks.is_empty() {
                return Some(styled.into_any_element());
            }
            let ranges: Vec<std::ops::Range<usize>> = clicks
                .iter()
                .filter_map(|(range, _)| find_range(&text, range))
                .collect();
            let targets: Vec<String> = clicks.iter().map(|(_, target)| target.clone()).collect();
            let view = cx.entity().downgrade();
            return Some(
                InteractiveText::new(
                    SharedString::from(format!("{}-text-{}", self.id, hash_of(&text))),
                    styled,
                )
                .on_click(ranges, move |index, window, cx| {
                    let Some(target) = targets.get(index).cloned() else {
                        return;
                    };
                    view.update(cx, |this, cx| this.activate_link(&target, window, cx))
                        .ok();
                })
                .into_any_element(),
            );
        }
        let pieces: Vec<AnyElement> = run
            .iter()
            .filter_map(|(position, node)| match node {
                Node::Text(text) => {
                    let text = if within.pre {
                        text.clone()
                    } else {
                        collapse(text)
                    };
                    (!text.trim().is_empty())
                        .then(|| div().child(SharedString::from(text)).into_any_element())
                }
                Node::Element(element) => Some(self.element(
                    element,
                    within,
                    *position == 0,
                    position.saturating_add(1) == count,
                    cx,
                )),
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
    pub(super) fn is_styled_text(&self, element: &Element, within: &Within, cx: &App) -> bool {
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
        let mut steps = within.steps.clone();
        steps.push(self.step(element, false, false, cx));
        let style = self.style_of(&steps, within.font, cx);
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
        !boxed
            && element.children.iter().all(|child| match child {
                Node::Text(_) => true,
                Node::Element(child) => {
                    let mut inner = within.clone();
                    inner.steps = steps.clone();
                    self.is_styled_text(child, &inner, cx)
                }
            })
    }

    /// Adds the text of `node` to `out`, with a span for each styled
    /// element and a click range for each link or clickable element.
    pub(super) fn collect_spans(
        &self,
        node: &Node,
        within: &Within,
        first: bool,
        last: bool,
        out: &mut SpanCollector,
        cx: &App,
    ) {
        match node {
            Node::Text(own) => out.text.push_str(own),
            Node::Element(element) if element.tag == "br" => out.text.push('\n'),
            Node::Element(element) => {
                let mut steps = within.steps.clone();
                steps.push(self.step(element, first, last, cx));
                let style = self.style_of(&steps, within.font, cx);
                let start = out.text.len();
                let inner = Within {
                    steps,
                    font: style.font_size.unwrap_or(within.font),
                    pre: within.pre,
                };
                let count = element.children.len();
                for (index, child) in element.children.iter().enumerate() {
                    self.collect_spans(child, &inner, index == 0, index + 1 == count, out, cx);
                }
                let content = out.text[start..].to_owned();
                out.spans
                    .push((start..out.text.len(), highlight(&style), content.clone()));
                let clickable =
                    element.tag == "a" || element.words("data-events").any(|word| word == "click");
                if clickable {
                    let target = match element.attribute("href") {
                        Some(href) => format!("href:{href}"),
                        None => element.id().unwrap_or_default().to_owned(),
                    };
                    if !target.is_empty() {
                        out.clicks.push((content, target));
                    }
                }
            }
        }
    }

    /// A link or a clickable span was clicked.
    pub(super) fn activate_link(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target.strip_prefix("href:") {
            Some(href) => self.follow(href, window, cx),
            None => self.press(target, cx),
        }
    }

    /// Follows a link inside `<refmd-markdown>` (section 5.7). Official
    /// bundled document-type views (Journal, Slides, Canvas) follow the normal
    /// document policy (external links with confirmation dialog, wikilinks,
    /// and attachments of the open document); all other plugin views keep
    /// strict C11 origin-grant confinement via [`Self::follow`].
    pub(super) fn follow_markdown(
        &mut self,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let official_doc = self.is_official_document_view();
        if official_doc && let Some(encoded) = href.strip_prefix(WIKILINK_LINK) {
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
        if official_doc {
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
        let granted: Vec<String> = self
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
                            Some(origin.clone())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        crate::shared::links::activate_with(
            href,
            move |url| {
                granted
                    .iter()
                    .any(|origin| url.starts_with(&format!("{origin}/")) || url == origin)
            },
            window,
            cx,
        );
    }

    /// Draws an element.
    pub(super) fn element(
        &self,
        element: &Element,
        within: &Within,
        first: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = self.step(element, first, last, cx);
        let mut steps = within.steps.clone();
        steps.push(step.clone());
        let style = self.style_of(&steps, within.font, cx);
        if style.display == Some(CssDisplay::None) || element.has("hidden") {
            return div().into_any_element();
        }
        let font = style
            .font_size
            .or(style.font_size_em.map(|em| em * within.font))
            .unwrap_or(within.font);
        let inner = Within {
            steps: steps.clone(),
            font,
            pre: within.pre || element.tag == "pre",
        };
        let mut refinement = StyleRefinement::default();
        let mut resolved = style.clone();
        if resolved.font_size.is_none() && resolved.font_size_em.is_some() {
            resolved.font_size = Some(font);
        }
        refine(&mut refinement, &resolved, cx);
        let hover = self.state_refinement(&steps, States::HOVER, &style, within.font, cx);
        let active = self.state_refinement(&steps, States::ACTIVE, &style, within.font, cx);
        let id = element.id().map(str::to_owned);
        let element_id: ElementId = match &id {
            Some(id) => ElementId::Name(format!("plugin-{id}").into()),
            None => ElementId::Name(
                format!(
                    "{}:{}",
                    self.id,
                    hash_of(&(
                        &steps.len(),
                        &element.tag,
                        element.text().len(),
                        first,
                        last
                    ))
                )
                .into(),
            ),
        };
        match element.tag.as_str() {
            "button" => self.button(
                element,
                element_id,
                InteractiveStyles {
                    base: refinement,
                    hover,
                    active,
                },
                &inner,
                cx,
            ),
            "input" => self.input(element, refinement, cx),
            "textarea" => self.textarea(element, refinement, cx),
            "select" => self.select(element, element_id, refinement, cx),
            "img" => self.image(element, refinement),
            "svg" => self.inline_svg(element, refinement),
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
            "refmd-markdown" => self.markdown(element, element_id, refinement, &inner, cx),
            "refmd-list" => self.list(element, element_id, refinement, &inner, cx),
            "refmd-timer" | "refmd-clock" => self.clock(element, refinement),
            "refmd-menu" => div().into_any_element(),
            "refmd-editor" => self.textarea(element, refinement, cx),
            "refmd-canvas" => self.canvas(element, element_id, refinement, cx),
            "details" => self.details(element, element_id, refinement, &inner, cx),
            "hr" => {
                let mut rule = div().w_full();
                rule.style().refine(&refinement);
                rule.into_any_element()
            }
            _ => self.boxed(
                element,
                element_id,
                InteractiveStyles {
                    base: refinement,
                    hover,
                    active,
                },
                &inner,
                &style,
                cx,
            ),
        }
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
        (style != *base).then(|| {
            let mut refinement = StyleRefinement::default();
            refine(&mut refinement, &style, cx);
            refinement
        })
    }

    /// A box: a container element, with its events, dragging, dropping,
    /// context menu, and list marker.
    pub(super) fn boxed(
        &self,
        element: &Element,
        element_id: ElementId,
        styles: InteractiveStyles,
        inner: &Within,
        style: &PartStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let InteractiveStyles {
            base: refinement,
            hover,
            active,
        } = styles;
        let id = element.id().map(str::to_owned);
        let flex = matches!(style.display, Some(CssDisplay::Flex | CssDisplay::Grid));
        let mut children = self.flow_as(&element.children, inner, flex, cx);
        // A list item's marker.
        if element.tag == "li" {
            let marker = inner.steps.iter().rev().nth(1).map(|parent| {
                let parent_style =
                    self.style_of(&inner.steps[..inner.steps.len() - 1], inner.font, cx);
                (parent.tag.clone(), parent_style.list_style)
            });
            match marker {
                Some((_, Some(ListStyle::Disc))) => children.insert(
                    0,
                    div().flex_none().w(px(14.)).child("•").into_any_element(),
                ),
                Some((_, Some(ListStyle::Decimal))) => {
                    let number = element_position(element, &self.markup).map_or(1, |n| n + 1);
                    children.insert(
                        0,
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .child(format!("{number}."))
                            .into_any_element(),
                    )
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
        // Its content is inside it, before what measures it.
        container = container.children(children);
        if let Some(id) = &id {
            // Scrolling (x, y, or both), kept by identifier.
            let scroll_x = matches!(
                style.overflow_x,
                Some(crate::shared::theme_values::Overflow::Scroll)
            );
            let scroll_y = matches!(
                style.overflow_y,
                Some(crate::shared::theme_values::Overflow::Scroll)
            );
            if scroll_x && scroll_y {
                let handle = self.scroll_handle(id);
                container = container.overflow_scroll().track_scroll(&handle);
            } else if scroll_y {
                let handle = self.scroll_handle(id);
                container = container.overflow_y_scroll().track_scroll(&handle);
            } else if scroll_x {
                let handle = self.scroll_handle(id);
                container = container.overflow_x_scroll().track_scroll(&handle);
            }
            let clickable = events.iter().any(|event| event == "click") || element.tag == "summary";
            if clickable {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                let keyed = id.clone();
                container = container
                    .track_focus(&focus)
                    .when(element.attribute("role").is_none(), |this| {
                        this.role(Role::Button)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.press(&target, cx)))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.press(&keyed, cx);
                            cx.stop_propagation();
                        }
                    }));
            }
            if events.iter().any(|event| event == "dblclick") {
                let target = id.clone();
                container =
                    container.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            this.event(&target, "dblclick", Value::Null, cx);
                        }
                    }));
            }
            // Keys the element asks for, with focus on it or inside it.
            let keys: Vec<String> = element.words("data-keys").map(str::to_owned).collect();
            if !keys.is_empty() {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                container = container.track_focus(&focus).on_key_down(cx.listener(
                    move |this, event: &KeyDownEvent, _, cx| {
                        let pressed = key_name(&event.keystroke);
                        if keys.iter().any(|key| key.eq_ignore_ascii_case(&pressed)) {
                            this.event(&target, "key", pressed.into(), cx);
                            cx.stop_propagation();
                        }
                    },
                ));
            }
            // Dragging, and its alternative from the keyboard.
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
                let destinations = self.destinations(kind, id);
                if !destinations.is_empty() {
                    let view = cx.entity().downgrade();
                    let moved = id.clone();
                    let container = container.context_menu(move |mut menu, _, _| {
                        for (target, index, label) in destinations.clone() {
                            let view = view.clone();
                            let moved = moved.clone();
                            menu =
                                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.event(
                                            &target,
                                            "drop",
                                            json!({ "drag": moved, "index": index }),
                                            cx,
                                        )
                                    })
                                    .ok();
                                }));
                        }
                        menu
                    });
                    return container.into_any_element();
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
                        this.event(&target, "drop", value, cx);
                    }));
            }
            // A context menu of its own.
            if element.has("data-context")
                && let Some(menu) = element.children.iter().find_map(|child| match child {
                    Node::Element(menu) if menu.tag == "refmd-menu" => Some(menu.clone()),
                    _ => None,
                })
            {
                let view = cx.entity().downgrade();
                let items = menu_items(&menu);
                return container
                    .context_menu(move |popup, _, _| fill_menu(popup, &items, &view))
                    .into_any_element();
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
        container.into_any_element()
    }
}
