//! The user interface shared by the desktop and web clients: what it shows
//! and the backend it asks, which the desktop answers from its engine and the
//! web client from its engine worker.

pub mod account_reset;
pub mod appearance;
pub mod appearance_view;
pub mod attachments;
pub mod audit;
pub mod backend;
pub mod blocks;
pub mod commands;
pub mod comments;
pub mod contrast;
pub mod doclinks;
pub mod editor;
pub mod enrollment;
pub mod forks;
pub mod history;
pub mod icons;
pub mod incompatible;
pub mod layout;
pub mod links;
pub mod lists;
pub mod manage;
pub mod model;
pub mod moving;
pub mod panels;
pub mod panes;
pub mod plugins;
pub mod presence;
pub mod preview;
pub mod publish;
pub mod rendered;
pub mod shell;
pub mod shortcuts;
pub mod sidebar_tree;
pub mod tabs;
pub mod tags;
pub mod text;
pub mod theme_builtin;
pub mod theme_fonts;
pub mod theme_package;
pub mod theme_parts;
pub mod theme_render;
pub mod theme_settings;
pub mod theme_store;
pub mod theme_style;
pub mod theme_values;
pub mod transfer;
pub mod workbench;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod editing_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use backend::{Backend, Features, Reply, settle, settle_in};
pub use model::{
    BackendEvent, DocumentItem, ItemId, PresenceUpdate, SearchItem, Status, WorkspaceItem,
};

/// Opens the dropdown menu of the button `trigger` and chooses its item
/// labelled `label`, as a person would with the pointer.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn choose_menu_item(
    window: &mut gpui_kit::Window,
    trigger: &'static str,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
    window.click(trigger, cx);
    window.render_frame(cx);
    let center = window.find_by_label(label).bounds().center();
    window.pointer_down(center, gpui_kit::MouseButton::Left, cx);
    window.pointer_up(center, gpui_kit::MouseButton::Left, cx);
}
