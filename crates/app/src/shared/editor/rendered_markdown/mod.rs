//! Live Preview styling and inline Markdown formatting helpers for
//! [`crate::shared::rendered::RenderedEditor`].
//!
//! Computes block-level typography (headings, fenced code, quotes, tables) and
//! byte-range [`gpui_kit::component::input::TextDecoration`]s for inline
//! Markdown syntax so that the active block keeps its visual hierarchy while
//! editing, with Markdown delimiters dimmed in live preview.

mod decorations;
mod editing;
mod inline_render;
mod inline_tokens;
mod table;
mod text_view_ext;
mod units;

pub use decorations::{
    decorations_to_highlights, frontmatter_line_decorations, inline_decorations,
    source_line_decorations, table_line_decorations,
};
pub use editing::{
    map_display_byte_to_source_byte, map_source_byte_to_display_byte,
    map_source_char_to_display_byte, toggle_inline_format, toggle_inline_wrap,
};
pub use inline_render::render_inline_styled;
pub use inline_tokens::split_trailing_block_id;
pub(crate) use inline_tokens::{InlineToken as MarkdownInlineToken, next_inline_token};
pub use table::{ParsedTable, TableAlign, parse_gfm_table};
pub use text_view_ext::{
    PreparedMarkdown, RefmdMarkdownOptions, TagClickHandler, apply_refmd_range_highlights,
    callout_appearance, prepare_markdown_for_text_view, refmd_markdown_extensions,
    refmd_markdown_extensions_with,
};
#[cfg(test)]
pub use units::split_live_units;
pub use units::{
    ActiveBlockStyle, LiveUnit, LiveUnitKind, active_block_style, callout_body_lines,
    math_block_body, split_live_units_with, split_source_units, unit_typography,
};

#[cfg(test)]
use gpui_kit::{FontStyle, FontWeight};

#[cfg(test)]
mod tests;
