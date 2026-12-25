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

    /// Serializes this route to an absolute URL path.
    #[cfg(target_arch = "wasm32")]
    pub fn to_path(&self) -> String {
        match self {
            AppRoute::Home => "/".to_owned(),
            AppRoute::Workspace(workspace) => format!("/{}", workspace.encode()),
            AppRoute::Document {
                workspace,
                resource,
            } => format!("/{}/{}", workspace.encode(), resource.encode()),
            AppRoute::Settings(None) => "/settings".to_owned(),
            AppRoute::Settings(Some(page)) => format!("/settings/{page}"),
        }
    }

    /// Parses a URL pathname into an [`AppRoute`].
    #[cfg(target_arch = "wasm32")]
    pub fn from_path(path: &str) -> Option<Self> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return Some(AppRoute::Home);
        }
        let segments: Vec<&str> = trimmed.split('/').collect();
        match segments.as_slice() {
            ["settings"] => Some(AppRoute::Settings(None)),
            ["settings", page] if !page.is_empty() => {
                Some(AppRoute::Settings(Some((*page).to_owned())))
            }
            [workspace] => ItemId::decode(workspace).map(AppRoute::Workspace),
            [workspace, resource] => Some(AppRoute::Document {
                workspace: ItemId::decode(workspace)?,
                resource: ItemId::decode(resource)?,
            }),
            _ => None,
        }
    }
}
