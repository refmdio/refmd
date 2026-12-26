//! Indexed [`Stylesheet`] storage and style resolution.

use std::collections::{HashMap, HashSet};

use cssparser::{Parser, StyleSheetParser};

use super::parser::{
    Declaration, InlineStyle, Issue, Rule, Rules, StyleReport, contains_viewport_unit, first_line,
    longhand_uses_viewport,
};
use super::part_style::PartStyle;
use super::selector::{Media, PLUGIN_VIEW, Part, StateIndex, States, Vocabulary};
use super::substitute::{Budget, substitute};
use super::tokens::Variables;
use crate::shared::theme_values::{Longhand, parse_value};

/// A parsed stylesheet.
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    /// Whether it is a plugin's, which takes lengths relative to the font
    /// size and the view.
    plugin: bool,
    rules: Vec<Rule>,
    /// Rules indexed by rightmost `#id` (highest selectivity).
    by_id: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost `.class` (second selectivity).
    by_class: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost tag/part name (third selectivity).
    by_name: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost `[attr]` (fourth selectivity).
    by_attr: HashMap<String, Vec<(usize, usize)>>,
    /// Truly universal selectors.
    universal: Vec<(usize, usize)>,
    /// All explicit tag/part names styled by any selector (for `styles()`).
    styled_names: HashSet<String>,
    /// Fast per-element applicability index for `:hover` and `:active`.
    hover_index: StateIndex,
    active_index: StateIndex,
    /// Sorted unique `@media` width breakpoints (`min-width` / `max-width`).
    media_breakpoints: Vec<f32>,
    /// Whether any declaration in this stylesheet uses `vw` / `vh` units.
    uses_viewport_units: bool,
    /// Whether any rule declares a custom property (`--*`). When `false`,
    /// `var()` resolution skips ancestor walks completely.
    has_custom_declarations: bool,
    report: StyleReport,
}

impl Stylesheet {
    /// Parses a stylesheet. Rules with unknown names, unsupported selectors,
    /// or unsupported at-rules are left out, and so are declarations that
    /// are not understood; each is reported.
    pub fn parse(text: &str, vocabulary: &Vocabulary) -> Self {
        Self::parse_scoped(text, vocabulary, None)
    }

    /// Parses a plugin's stylesheet (plugins, section 5.6): its selectors
    /// name the elements of its views and apply inside them only, as if each
    /// began with `plugin-view[id="<plugin>"]`, so that a plugin cannot
    /// restyle the client's interface.
    pub fn parse_for_plugin(text: &str, vocabulary: &Vocabulary, plugin: &str) -> Self {
        Self::parse_scoped(text, vocabulary, Some(plugin))
    }

    fn parse_scoped(text: &str, vocabulary: &Vocabulary, plugin: Option<&str>) -> Self {
        let mut parser = Parser::new(text);
        let mut rules_parser = Rules {
            vocabulary,
            plugin,
            media: Media::default(),
            report: StyleReport::default(),
            rules: Vec::new(),
        };
        let results: Vec<_> = StyleSheetParser::new(&mut parser, &mut rules_parser).collect();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    rules_parser
                        .report
                        .issues
                        .push((location.line + 1, Issue::Selector(text)));
                }
            }
        }
        let Rules { report, rules, .. } = rules_parser;
        let mut by_id: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_class: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_attr: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut universal: Vec<(usize, usize)> = Vec::new();
        let mut styled_names: HashSet<String> = HashSet::new();
        let mut hover_index = StateIndex::default();
        let mut active_index = StateIndex::default();
        let mut media_breakpoints: Vec<f32> = Vec::new();
        let mut uses_viewport_units = false;
        let mut has_custom_declarations = false;
        for (rule_index, rule) in rules.iter().enumerate() {
            if let Some(min_w) = rule.media.min_width {
                media_breakpoints.push(min_w);
            }
            if let Some(max_w) = rule.media.max_width {
                media_breakpoints.push(max_w);
            }
            for decl in &rule.declarations {
                match decl {
                    Declaration::Custom { text, .. } => {
                        has_custom_declarations = true;
                        if contains_viewport_unit(text) {
                            uses_viewport_units = true;
                        }
                    }
                    Declaration::Deferred { text, .. } => {
                        if contains_viewport_unit(text) {
                            uses_viewport_units = true;
                        }
                    }
                    Declaration::Parsed(longhands) => {
                        if longhands.iter().any(longhand_uses_viewport) {
                            uses_viewport_units = true;
                        }
                    }
                }
            }
            for (selector_index, selector) in rule.selectors.iter().enumerate() {
                let last = &selector.compounds[selector.compounds.len() - 1];
                if !last.name.is_empty() {
                    styled_names.insert(last.name.clone());
                }
                if last.states.contains(States::HOVER) {
                    hover_index.record(last);
                }
                if last.states.contains(States::ACTIVE) {
                    active_index.record(last);
                }
                // Bucket priority: #id > .class > tag > [attr] > *
                if let Some(id) = &last.id {
                    by_id
                        .entry(id.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some(first_class) = last.classes.first() {
                    by_class
                        .entry(first_class.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if !last.name.is_empty() {
                    by_name
                        .entry(last.name.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some((attr, _)) = last.attributes.first() {
                    by_attr
                        .entry(attr.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some(attr) = last.present.first() {
                    by_attr
                        .entry(attr.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else {
                    universal.push((rule_index, selector_index));
                }
            }
        }
        media_breakpoints.sort_by(|a, b| a.total_cmp(b));
        media_breakpoints.dedup_by(|a, b| a.to_bits() == b.to_bits());
        Self {
            plugin: plugin.is_some(),
            rules,
            by_id,
            by_class,
            by_name,
            by_attr,
            universal,
            styled_names,
            hover_index,
            active_index,
            media_breakpoints,
            uses_viewport_units,
            has_custom_declarations,
            report,
        }
    }

    pub fn report(&self) -> &StyleReport {
        &self.report
    }

    /// Whether a rule styles parts named `name`.
    pub fn styles(&self, name: &str) -> bool {
        self.styled_names.contains(name)
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Sorted `@media` width breakpoints (`min-width` / `max-width`) in pixels.
    pub fn media_breakpoints(&self) -> &[f32] {
        &self.media_breakpoints
    }

    /// Whether any rule in this stylesheet references `vw` or `vh` units.
    pub fn uses_viewport_units(&self) -> bool {
        self.uses_viewport_units
    }

    /// Whether any `:hover` / `:active` rule in this stylesheet could match
    /// `part` as its subject.
    pub fn uses_state_for(&self, state: States, part: &Part) -> bool {
        match state {
            States::HOVER => self.hover_index.may_match(part),
            States::ACTIVE => self.active_index.may_match(part),
            _ => self.uses_state(state),
        }
    }

    /// The rules that apply to the last part of `chain`, in cascade order:
    /// by specificity, then by their order in the stylesheet.
    fn matching(&self, chain: &[Part], dark: bool, width: Option<f32>) -> Vec<usize> {
        let Some(last) = chain.last() else {
            return Vec::new();
        };
        let mut matched: Vec<((u16, u16), usize)> = Vec::new();
        let mut consider = |candidates: &[(usize, usize)]| {
            for &(rule_index, selector_index) in candidates {
                let rule = &self.rules[rule_index];
                let applies = rule.media.applies(dark, width);
                let selector = &rule.selectors[selector_index];
                if applies && selector.matches(chain) {
                    // A rule that matches through several selectors counts with
                    // its most specific one.
                    match matched.iter_mut().find(|(_, known)| *known == rule_index) {
                        Some(entry) => entry.0 = entry.0.max(selector.specificity),
                        None => matched.push((selector.specificity, rule_index)),
                    }
                }
            }
        };
        if !self.by_id.is_empty()
            && let Some(id) = last.attribute("id")
            && let Some(by_id) = self.by_id.get(id)
        {
            consider(by_id);
        }
        if !self.by_class.is_empty()
            && let Some(class_attr) = last.attribute("class")
        {
            for cls in class_attr.split_ascii_whitespace() {
                if let Some(by_class) = self.by_class.get(cls) {
                    consider(by_class);
                }
            }
        }
        if let Some(by_name) = self.by_name.get(last.name) {
            consider(by_name);
        }
        if !self.by_attr.is_empty() {
            for (name, _) in last.attributes {
                if let Some(by_attr) = self.by_attr.get(*name) {
                    consider(by_attr);
                }
            }
        }
        if !self.universal.is_empty() {
            consider(&self.universal);
        }
        matched.sort();
        matched.into_iter().map(|(_, rule)| rule).collect()
    }

    /// The custom properties in effect at the last part of `chain`, as CSS
    /// computes them: each part's declarations, with their `var()`
    /// resolved at that part, over the values its parent inherits.
    /// The tokens of `variables` are inherited from the window, under every
    /// declaration; its settings take precedence everywhere.
    fn custom_properties(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
        budget: &mut Budget,
    ) -> HashMap<String, String> {
        let mut computed: HashMap<String, String> = variables.tokens.clone();
        for end in 1..=chain.len() {
            let mut declared: Vec<(&String, &String)> = Vec::new();
            for rule in self.matching(&chain[..end], dark, width) {
                for declaration in &self.rules[rule].declarations {
                    if let Declaration::Custom { name, text } = declaration {
                        declared.retain(|(known, _)| *known != name);
                        declared.push((name, text));
                    }
                }
            }
            if declared.is_empty() {
                continue;
            }
            let mut scope = computed.clone();
            for (name, text) in &declared {
                scope.insert((*name).clone(), (*text).clone());
            }
            scope.extend(
                variables
                    .settings
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
            for (name, text) in declared {
                // A value that cannot be resolved makes the property
                // invalid, and its uses fall back.
                match substitute(text, &scope, budget) {
                    Some(value) => computed.insert(name.clone(), value),
                    None => computed.remove(name),
                };
            }
        }
        computed.extend(
            variables
                .settings
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        computed
    }

    /// The style of the last part of `chain`.
    pub fn style(&self, chain: &[Part], dark: bool, variables: &Variables) -> PartStyle {
        self.style_at(chain, dark, None, variables)
    }

    /// Attribute names (other than `class`) inspected by any selector in this
    /// stylesheet (`"id"` is included only when `#id` or `[id=...]` selectors
    /// exist on non-`plugin-view` compounds; skips both the synthetic index-0
    /// wrapper in plugin sheets and `plugin-view[id="..."]` in theme sheets).
    pub fn selector_attributes(&self) -> HashSet<String> {
        let mut attrs = HashSet::new();
        let skip = usize::from(self.plugin);
        for rule in &self.rules {
            for selector in &rule.selectors {
                for compound in selector.compounds.iter().skip(skip) {
                    let is_plugin_view = compound.name == PLUGIN_VIEW;
                    if compound.id.is_some() && !is_plugin_view {
                        attrs.insert("id".to_owned());
                    }
                    for (name, _) in &compound.attributes {
                        if is_plugin_view && name == "id" {
                            continue;
                        }
                        attrs.insert(name.clone());
                    }
                    for name in &compound.present {
                        if is_plugin_view && name == "id" {
                            continue;
                        }
                        attrs.insert(name.clone());
                    }
                }
            }
        }
        attrs
    }

    /// Whether any selector in this stylesheet references `state`.
    pub fn uses_state(&self, state: States) -> bool {
        self.rules.iter().any(|rule| {
            rule.selectors.iter().any(|selector| {
                selector
                    .compounds
                    .iter()
                    .any(|compound| compound.states.contains(state))
            })
        })
    }

    pub fn style_at(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
    ) -> PartStyle {
        self.style_at_with_inline(chain, dark, width, variables, None)
    }

    /// Computes the style of `chain` from this stylesheet and optionally
    /// overlays `inline` (`style="..."`) declarations evaluated in the same
    /// custom-property scope (so `style="color: var(--plugin-var)"` resolves
    /// plugin custom properties without a second ancestor walk).
    pub fn style_at_with_inline(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
        inline: Option<&InlineStyle>,
    ) -> PartStyle {
        let mut style = PartStyle::default();
        let matching = self.matching(chain, dark, width);
        let has_inline = inline.is_some_and(|inline| !inline.is_empty());
        if matching.is_empty() && !has_inline {
            return style;
        }
        let mut custom: Option<HashMap<String, String>> = None;
        let mut budget = Budget::new();
        let apply_declarations = |declarations: &[Declaration],
                                  plugin_mode: bool,
                                  custom: &mut Option<HashMap<String, String>>,
                                  budget: &mut Budget,
                                  style: &mut PartStyle| {
            for declaration in declarations {
                match declaration {
                    Declaration::Parsed(longhands) => {
                        for longhand in longhands {
                            style.set(longhand);
                        }
                    }
                    Declaration::Deferred { property, text } => {
                        let scope: &HashMap<String, String> = if let Some(custom_map) =
                            custom.as_ref()
                        {
                            custom_map
                        } else if !self.has_custom_declarations && variables.settings.is_empty() {
                            &variables.tokens
                        } else {
                            custom.get_or_insert_with(|| {
                                if !self.has_custom_declarations {
                                    let mut map = variables.tokens.clone();
                                    map.extend(
                                        variables
                                            .settings
                                            .iter()
                                            .map(|(name, value)| (name.clone(), value.clone())),
                                    );
                                    map
                                } else {
                                    self.custom_properties(chain, dark, width, variables, budget)
                                }
                            })
                        };
                        // Invalid once substituted: the declaration does
                        // nothing.
                        if let Some(text) = substitute(text, scope, budget)
                            && let Ok(parsed) = parse_value(*property, &text)
                            && (plugin_mode || !parsed.longhands.iter().any(Longhand::is_relative))
                        {
                            for longhand in &parsed.longhands {
                                style.set(longhand);
                            }
                        }
                    }
                    Declaration::Custom { .. } => {}
                }
            }
        };
        for rule in matching {
            apply_declarations(
                &self.rules[rule].declarations,
                self.plugin,
                &mut custom,
                &mut budget,
                &mut style,
            );
        }
        if let Some(inline) = inline.filter(|inline| !inline.is_empty()) {
            // Inline custom properties override inherited ones on this element.
            let inline_customs: Vec<(&String, &String)> = inline
                .declarations
                .iter()
                .filter_map(|decl| match decl {
                    Declaration::Custom { name, text } => Some((name, text)),
                    _ => None,
                })
                .collect();
            if !inline_customs.is_empty() {
                let base = custom.get_or_insert_with(|| {
                    if !self.has_custom_declarations {
                        let mut map = variables.tokens.clone();
                        map.extend(
                            variables
                                .settings
                                .iter()
                                .map(|(name, value)| (name.clone(), value.clone())),
                        );
                        map
                    } else {
                        self.custom_properties(chain, dark, width, variables, &mut budget)
                    }
                });
                let mut scope = base.clone();
                for (name, text) in &inline_customs {
                    scope.insert((*name).clone(), (*text).clone());
                }
                scope.extend(
                    variables
                        .settings
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
                for (name, text) in inline_customs {
                    match substitute(text, &scope, &mut budget) {
                        Some(value) => base.insert(name.clone(), value),
                        None => base.remove(name),
                    };
                }
                base.extend(
                    variables
                        .settings
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
            }
            apply_declarations(
                &inline.declarations,
                true,
                &mut custom,
                &mut budget,
                &mut style,
            );
        }
        style
    }
}
