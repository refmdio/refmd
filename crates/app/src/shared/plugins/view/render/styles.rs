//! Per-frame style memoization, cascade resolution, interactive state refinements,
//! and focus/scroll handle lookup for [`PluginView`].

use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use super::super::helpers::*;
use super::super::{PluginView, Step, inline_style};
use crate::shared::plugins::markup::Element;
use crate::shared::theme_parts::refine;
use crate::shared::theme_style::{Part, PartStyle, States};

impl PluginView {
    /// Prepares the per-frame theme/variable snapshot and invalidates the
    /// style memo only when dark mode, contrast enforcement, theme stylesheet,
    /// theme variables, or relevant viewport dimensions (viewport units or
    /// crossed `@media` breakpoints) actually changed.
    pub(in super::super) fn prepare_frame_styles(&self, cx: &App) {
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
    pub(in super::super) fn style_of(&self, steps: &[Step], font: f32, cx: &App) -> Rc<PartStyle> {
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

    pub(super) fn interactive_refinements(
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

    /// The refinement of an element in a state (`:hover`, `:active`), if
    /// the rules give it more than without.
    pub(in super::super) fn state_refinement(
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

    pub(in super::super) fn focus_handle(&self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(in super::super) fn scroll_handle(&self, id: &str) -> ScrollHandle {
        self.scrolls
            .borrow_mut()
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// The step of an element at `path`, with its structural states computed
    /// in O(1) via [`StructuralIndex`] and `focused_path`.
    pub(in super::super) fn step(
        &self,
        element: &Element,
        path: &[usize],
        first: bool,
        last: bool,
    ) -> Step {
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
}
