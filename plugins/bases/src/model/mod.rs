//! Data model, multi-view configuration persistence, filter builder, multi-rule
//! sorting, property selection, summaries, Cards/List settings, and Kanban
//! grouping for the official Bases (`org.refmd.bases`) plugin.

mod query;
mod schema;
mod view_data;

#[cfg(test)]
mod tests;

pub use query::{DocRow, format_epoch_date, is_hex_color};
pub use schema::{
    BUILTIN_COLUMN_PROPS, BaseConfig, BaseView, ComputedIndex, FilterGroup, FilterOp, FilterRule,
    SortRule, UiState, is_builtin_property, is_valid_summary_mode, layout_icon_name,
    parse_date_key, property_label,
};
pub use view_data::build_view_data;
