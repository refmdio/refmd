//! Dialogs of pages: one large dialog with its pages listed on the left
//! and the chosen page beside them. The settings are one, with the account,
//! the appearance, the plugins, and the keyboard shortcuts; a workspace's
//! members, audit log, trash, and transfers are another, so that what
//! belongs together is shown alike. The clients add their pages.

mod feature_pages;
mod nvim;
mod paged;
mod plugin_host;
mod workbench;

pub use paged::{
    DynamicText, PagedView, SettingsPage, clamp_dialog_width, open_paged_dialog, setting_row,
};
