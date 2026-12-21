//! Selector types, part vocabulary, media predicates, and memoized selector
//! matching.

use std::collections::{BTreeSet, HashSet};

use super::MAX_COMPOUNDS;

/// The states a part can be in (themes section 4.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct States(u16);

impl States {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    pub const SELECTED: Self = Self(1 << 4);
    pub const DISABLED: Self = Self(1 << 5);
    pub const CHECKED: Self = Self(1 << 6);
    /// The focus is in the part, in plugin views.
    pub const FOCUS_WITHIN: Self = Self(1 << 7);
    pub const FIRST_CHILD: Self = Self(1 << 8);
    pub const LAST_CHILD: Self = Self(1 << 9);
    /// The part has no content.
    pub const EMPTY: Self = Self(1 << 10);

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "hover" => Self::HOVER,
            "active" => Self::ACTIVE,
            "focus" => Self::FOCUS,
            "focus-visible" => Self::FOCUS_VISIBLE,
            "selected" => Self::SELECTED,
            "disabled" => Self::DISABLED,
            "checked" => Self::CHECKED,
            "focus-within" => Self::FOCUS_WITHIN,
            "first-child" => Self::FIRST_CHILD,
            "last-child" => Self::LAST_CHILD,
            "empty" => Self::EMPTY,
            _ => return None,
        })
    }

    pub fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// `other`'s states only when `on`.
    pub fn with_if(self, other: Self, on: bool) -> Self {
        if on { self.with(other) } else { self }
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(super) fn count(self) -> u16 {
        self.0.count_ones() as u16
    }
}

/// A part as the interface renders it: its name, its states, and its
/// attributes, such as `level` of a heading or `mode` of the editor.
#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    pub name: &'a str,
    pub states: States,
    pub attributes: &'a [(&'a str, &'a str)],
}

impl<'a> Part<'a> {
    pub const fn new(name: &'a str) -> Self {
        Self {
            name,
            states: States::NONE,
            attributes: &[],
        }
    }

    pub fn states(mut self, states: States) -> Self {
        self.states = states;
        self
    }

    pub fn attributes(mut self, attributes: &'a [(&'a str, &'a str)]) -> Self {
        self.attributes = attributes;
        self
    }

    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| *value)
    }
}

/// The names rules can use.
#[derive(Clone, Debug)]
pub struct Vocabulary {
    names: BTreeSet<String>,
}

/// The names of version 1 (themes sections 4.3 and 5).
const NAMES_1: &[&str] = &[
    "window",
    "sidebar",
    "sidebar-header",
    "tree",
    "tree-item",
    "workspace-switcher",
    "ribbon",
    "tab-bar",
    "tab",
    "pane",
    "pane-header",
    "editor",
    "status-bar",
    "command-palette",
    "dialog",
    "panel",
    "notification",
    "banner",
    "comment",
    "presence-caret",
    "presence-selection",
    "content",
    "heading",
    "paragraph",
    "list",
    "list-item",
    "task",
    "blockquote",
    "code-block",
    "code",
    "table",
    "table-header",
    "table-cell",
    "link",
    "rule",
    "image",
    "attachment",
    "diagram",
    "formula",
    "properties",
    "plugin-view",
    "syntax",
    "line-number",
];

/// The part that holds a plugin's view (themes section 10).
pub const PLUGIN_VIEW: &str = "plugin-view";

impl Vocabulary {
    /// The names of a version of the list, and of the versions before it
    /// that this client still accepts.
    pub fn version(_version: u64) -> Self {
        Self {
            names: NAMES_1.iter().map(|name| name.to_string()).collect(),
        }
    }

    pub fn knows(&self, name: &str) -> bool {
        self.names.contains(name)
    }
}

/// The appearance a rule applies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scheme {
    Light,
    Dark,
}

/// What a `@media` block selects its rules by: the appearance, and, in a
/// plugin's stylesheet, the width of the view, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Media {
    pub(super) scheme: Option<Scheme>,
    pub(super) min_width: Option<f32>,
    pub(super) max_width: Option<f32>,
}

impl Media {
    pub(super) fn applies(&self, dark: bool, width: Option<f32>) -> bool {
        let scheme = match self.scheme {
            None => true,
            Some(Scheme::Dark) => dark,
            Some(Scheme::Light) => !dark,
        };
        scheme
            && self
                .min_width
                .is_none_or(|min| width.is_some_and(|width| width >= min))
            && self
                .max_width
                .is_none_or(|max| width.is_some_and(|width| width <= max))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Combinator {
    Descendant,
    Child,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Compound {
    /// The part's name, or empty for any part, as in `.entry` inside a
    /// plugin's view.
    pub(super) name: String,
    pub(super) states: States,
    pub(super) attributes: Vec<(String, String)>,
    /// Attributes the part has, whatever their values: `[draggable]`.
    pub(super) present: Vec<String>,
    /// Words of the part's `class` attribute: `.entry`.
    pub(super) classes: Vec<String>,
    /// The part's `id` attribute: `#entries`.
    pub(super) id: Option<String>,
    /// Whether this compound is `:root` (maps to `plugin-view` in plugin
    /// stylesheets).
    pub(super) root: bool,
}

impl Compound {
    fn matches(&self, part: &Part) -> bool {
        (self.name.is_empty() || self.name == part.name)
            && part.states.contains(self.states)
            && self
                .attributes
                .iter()
                .all(|(name, value)| part.attribute(name) == Some(value.as_str()))
            && self
                .present
                .iter()
                .all(|name| part.attribute(name).is_some())
            && self
                .id
                .as_ref()
                .is_none_or(|id| part.attribute("id") == Some(id.as_str()))
            && (self.classes.is_empty() || {
                let class_attr = part.attribute("class").unwrap_or_default();
                self.classes.iter().all(|class| {
                    class_attr
                        .split_ascii_whitespace()
                        .any(|word| word == class)
                })
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Selector {
    /// From the outermost part to the part styled.
    pub(super) compounds: Vec<Compound>,
    /// Between each compound and the next.
    pub(super) combinators: Vec<Combinator>,
    /// Attributes and states, then names.
    pub(super) specificity: (u16, u16),
}

enum Memo {
    Small([u64; MAX_COMPOUNDS + 2]),
    Large { stride: usize, bits: Vec<bool> },
}

impl Memo {
    fn new(compounds: usize, ancestors_len: usize) -> Self {
        if ancestors_len < 64 && compounds <= MAX_COMPOUNDS + 1 {
            Self::Small([0; MAX_COMPOUNDS + 2])
        } else {
            let stride = ancestors_len + 1;
            Self::Large {
                stride,
                bits: vec![false; (compounds + 1) * stride],
            }
        }
    }

    fn is_failed(&self, index: usize, len: usize) -> bool {
        match self {
            Self::Small(rows) => (rows[index] & (1u64 << len)) != 0,
            Self::Large { stride, bits } => bits[index * stride + len],
        }
    }

    fn mark_failed(&mut self, index: usize, len: usize) {
        match self {
            Self::Small(rows) => rows[index] |= 1u64 << len,
            Self::Large { stride, bits } => bits[index * *stride + len] = true,
        }
    }
}

impl Selector {
    /// Whether the selector matches the last part of `chain` in
    /// `O(compounds * chain.len())` worst-case time via memoization.
    pub(super) fn matches(&self, chain: &[Part]) -> bool {
        let Some((last, ancestors)) = chain.split_last() else {
            return false;
        };
        let index = self.compounds.len() - 1;
        if !self.compounds[index].matches(last) {
            return false;
        }
        if index == 0 {
            return true;
        }
        let mut memo = Memo::new(self.compounds.len(), ancestors.len());
        self.ancestors_match(index, ancestors, &mut memo)
    }

    /// Whether the compounds before `index` match among `ancestors`, the
    /// parts above the one compound `index` matched.
    fn ancestors_match(&self, index: usize, ancestors: &[Part], memo: &mut Memo) -> bool {
        if index == 0 {
            return true;
        }
        if memo.is_failed(index, ancestors.len()) {
            return false;
        }
        let compound = &self.compounds[index - 1];
        let matched = match self.combinators[index - 1] {
            Combinator::Child => match ancestors.split_last() {
                Some((parent, rest)) => {
                    compound.matches(parent) && self.ancestors_match(index - 1, rest, memo)
                }
                None => false,
            },
            Combinator::Descendant => (0..ancestors.len()).rev().any(|at| {
                compound.matches(&ancestors[at])
                    && self.ancestors_match(index - 1, &ancestors[..at], memo)
            }),
        };
        if !matched {
            memo.mark_failed(index, ancestors.len());
        }
        matched
    }
}

/// Per-state rightmost-compound filter so `:hover` / `:active` style probes
/// only run on elements that can actually match a `:hover` / `:active` rule.
#[derive(Clone, Debug, Default)]
pub(super) struct StateIndex {
    any: bool,
    ids: HashSet<String>,
    classes: HashSet<String>,
    names: HashSet<String>,
    attrs: HashSet<String>,
}

impl StateIndex {
    pub(super) fn record(&mut self, compound: &Compound) {
        if let Some(id) = &compound.id {
            self.ids.insert(id.clone());
        } else if let Some(class) = compound.classes.first() {
            self.classes.insert(class.clone());
        } else if !compound.name.is_empty() {
            self.names.insert(compound.name.clone());
        } else if let Some((attr, _)) = compound.attributes.first() {
            self.attrs.insert(attr.clone());
        } else if let Some(attr) = compound.present.first() {
            self.attrs.insert(attr.clone());
        } else {
            self.any = true;
        }
    }

    pub(super) fn may_match(&self, part: &Part) -> bool {
        if self.any {
            return true;
        }
        if !self.ids.is_empty()
            && let Some(id) = part.attribute("id")
            && self.ids.contains(id)
        {
            return true;
        }
        if !self.classes.is_empty()
            && let Some(class_attr) = part.attribute("class")
            && class_attr
                .split_ascii_whitespace()
                .any(|cls| self.classes.contains(cls))
        {
            return true;
        }
        if !self.names.is_empty() && self.names.contains(part.name) {
            return true;
        }
        if !self.attrs.is_empty()
            && part
                .attributes
                .iter()
                .any(|(name, _)| self.attrs.contains(*name))
        {
            return true;
        }
        false
    }
}
