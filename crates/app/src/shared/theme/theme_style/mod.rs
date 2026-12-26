//! The theme stylesheet (themes sections 4 and 5): a subset of CSS whose
//! selectors name parts of the interface and of documents. The stylesheet
//! is parsed once; the style of a part is then computed from the chain of
//! parts from the window down to it, as the interface renders them, with
//! their states and attributes.
//!
//! What a theme can name is a vocabulary: the versioned list of names, to
//! which others can be added without changing the matcher, which knows
//! nothing of names. Inside a plugin's view, `plugin-view[id="…"]`, the
//! names are the plugin's own (themes section 10), so the parts a selector
//! names after `plugin-view` are not checked against the vocabulary.

mod parser;
mod part_style;
mod selector;
mod stylesheet;
mod substitute;
mod tokens;

/// The most parts of a selector.
const MAX_COMPOUNDS: usize = 16;

pub use parser::{InlineStyle, Issue, StyleReport};
pub use part_style::PartStyle;
pub use selector::{Part, States, Vocabulary};
pub use stylesheet::Stylesheet;
pub use tokens::Variables;
pub(super) use tokens::theme_fingerprint;

#[cfg(test)]
use selector::PLUGIN_VIEW;

#[cfg(test)]
use std::collections::{BTreeSet, HashMap};

#[cfg(test)]
use gpui_kit::Hsla;
#[cfg(test)]
use gpui_kit::component::Theme;

#[cfg(test)]
use crate::shared::theme_values::{
    Background, Display, FontFamily, Length, LineHeight, ListStyle, TextDecoration,
};
#[cfg(test)]
use substitute::{Budget, substitute};
#[cfg(test)]
use tokens::COLOR_TOKENS;

#[cfg(test)]
#[path = "../theme_style_tests.rs"]
mod tests;
