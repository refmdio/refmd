//! Client-side URL routing for the shared workbench.

use crate::shared::model::ItemId;

/// A client-side navigation route reflected in the web client's URL bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppRoute {
    Home,
    Workspace(ItemId),
    Document { workspace: ItemId, resource: ItemId },
    Settings(Option<String>),
}

impl AppRoute {
    /// Target workspace referenced by this route, if any.
    pub fn workspace(&self) -> Option<ItemId> {
        match self {
            AppRoute::Workspace(workspace) | AppRoute::Document { workspace, .. } => {
                Some(*workspace)
            }
            AppRoute::Home | AppRoute::Settings(_) => None,
        }
    }
}
