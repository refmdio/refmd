//! Browser URL pathname serialization and parsing for [`AppRoute`].

use crate::shared::model::ItemId;
use crate::shared::workbench::AppRoute;

impl AppRoute {
    /// Serializes this route to an absolute browser URL path.
    pub(crate) fn to_path(&self) -> String {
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

    /// Parses a browser URL pathname into an [`AppRoute`].
    pub(crate) fn from_path(path: &str) -> Option<Self> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_url_paths_round_trip_and_reject_invalid_segments() {
        let ws = ItemId([0x11; 16]);
        let doc = ItemId([0x22; 16]);
        for route in [
            AppRoute::Home,
            AppRoute::Settings(None),
            AppRoute::Settings(Some("account".into())),
            AppRoute::Workspace(ws),
            AppRoute::Document {
                workspace: ws,
                resource: doc,
            },
        ] {
            assert_eq!(AppRoute::from_path(&route.to_path()), Some(route));
        }
        assert_eq!(AppRoute::from_path(""), Some(AppRoute::Home));
        assert_eq!(AppRoute::from_path("/not-base64url!"), None);
        assert_eq!(AppRoute::from_path("/a/b/c"), None);
    }
}
