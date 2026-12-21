//! Server host formatting, workspace display name disambiguation, and default workspace selection.

use gpui_kit::SharedString;

use crate::i18n::tr;
use crate::shared::model::{ItemId, WorkspaceItem};

/// The part of a server's address to show in the status bar: its host and
/// port, without the scheme.
pub fn server_host(server: &str) -> SharedString {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.trim_end_matches('/').to_owned().into()
}

/// The name to show for a workspace.
pub fn workspace_name(workspace: &WorkspaceItem) -> SharedString {
    workspace
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tr("common.unnamed_workspace").to_string())
        .into()
}

/// Whether `name` is the default personal workspace name in English, Japanese,
/// or the active UI locale.
pub(crate) fn is_default_personal_name(name: Option<&str>) -> bool {
    let Some(trimmed) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let localized_default = tr("sign_in.default_workspace");
    trimmed.eq_ignore_ascii_case("Personal")
        || trimmed == "個人用"
        || trimmed.eq_ignore_ascii_case(localized_default.as_ref())
}

fn qualified_workspace_label(workspace: &WorkspaceItem, all: &[WorkspaceItem]) -> Option<String> {
    let base = workspace_name(workspace);
    let duplicate = all
        .iter()
        .filter(|other| {
            workspace_name(other)
                .trim()
                .eq_ignore_ascii_case(base.trim())
        })
        .count()
        > 1;
    let is_others_default_personal = !workspace.personal
        && workspace.owned_by_other
        && is_default_personal_name(workspace.name.as_deref());

    if !is_others_default_personal && !(duplicate && !workspace.personal) {
        return None;
    }

    let qualifier = workspace
        .owner_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| tr("workbench.shared_workspace").to_string());
    Some(format!("{base} ({qualifier})"))
}

/// The name to show for `workspace` within the full list `all` of workspaces
/// this account belongs to.
///
/// Shared workspaces owned by someone else that still carry a default personal
/// name (such as "Personal" or "個人用"), as well as shared workspaces whose
/// name collides with another workspace in `all`, are disambiguated with their
/// owner's name (or a localized "Shared" label when the owner's name is not yet
/// known).
pub fn workspace_display_name(workspace: &WorkspaceItem, all: &[WorkspaceItem]) -> SharedString {
    let Some(candidate) = qualified_workspace_label(workspace, all) else {
        return workspace_name(workspace);
    };
    let still_ambiguous = all
        .iter()
        .filter(|other| other.workspace != workspace.workspace)
        .any(|other| {
            qualified_workspace_label(other, all)
                .is_some_and(|label| label.eq_ignore_ascii_case(&candidate))
        });
    if still_ambiguous {
        let base = workspace_name(workspace);
        let qualifier = workspace
            .owner_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| tr("workbench.shared_workspace").to_string());
        let short = crate::shared::text::short_id(&workspace.workspace.0);
        format!("{base} ({qualifier} · {short})").into()
    } else {
        candidate.into()
    }
}

/// Picks the initial workspace when a device opens without an explicit
/// selection: prefers the user's personal workspace (especially one named with
/// the default personal label) over shared workspaces.
pub(crate) fn default_workspace(workspaces: &[WorkspaceItem]) -> Option<ItemId> {
    workspaces
        .iter()
        .find(|w| w.personal && is_default_personal_name(w.name.as_deref()))
        .or_else(|| workspaces.iter().find(|w| w.personal))
        .or_else(|| workspaces.first())
        .map(|w| w.workspace)
}

#[cfg(test)]
mod default_workspace_tests {
    use super::{default_workspace, workspace_display_name};
    use crate::shared::model::{ItemId, WorkspaceItem};

    fn ws(byte: u8, name: &str, personal: bool) -> WorkspaceItem {
        WorkspaceItem {
            workspace: ItemId([byte; 16]),
            name: Some(name.to_owned()),
            pending: false,
            can_edit: true,
            personal,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: !personal,
            owner_name: None,
        }
    }

    #[test]
    fn prefers_personal_workspace_over_alphabetically_earlier_shared_workspace() {
        let shared = ws(1, "Acme Team", false);
        let personal = ws(2, "Personal", true);
        let other_personal = ws(3, "Archive", true);

        assert_eq!(
            default_workspace(&[shared.clone(), other_personal.clone(), personal.clone()]),
            Some(personal.workspace)
        );
        assert_eq!(
            default_workspace(&[shared.clone(), other_personal.clone()]),
            Some(other_personal.workspace)
        );
        assert_eq!(
            default_workspace(std::slice::from_ref(&shared)),
            Some(shared.workspace)
        );
    }

    #[test]
    fn disambiguates_invited_personal_and_duplicate_shared_workspaces() {
        let own_personal = ws(1, "個人用", true);
        let mut alice_personal = ws(2, "個人用", false);
        alice_personal.owner_name = Some("Alice".to_owned());
        let mut unknown_personal = ws(3, "個人用", false);
        unknown_personal.owner_name = None;
        let mut team = ws(4, "Acme Team", false);
        team.owner_name = Some("Alice".to_owned());

        let all = vec![
            own_personal.clone(),
            alice_personal.clone(),
            unknown_personal.clone(),
            team.clone(),
        ];

        assert_eq!(workspace_display_name(&own_personal, &all), "個人用");
        assert_eq!(
            workspace_display_name(&alice_personal, &all),
            "個人用 (Alice)"
        );
        assert_eq!(
            workspace_display_name(&unknown_personal, &all),
            "個人用 (Shared)"
        );
        // A unique shared workspace keeps its clean name without noise.
        assert_eq!(workspace_display_name(&team, &all), "Acme Team");

        // Even if the invitee renamed their own personal workspace, someone
        // else's default-named personal workspace is still disambiguated.
        let own_renamed = ws(1, "マイノート", true);
        let renamed_list = vec![own_renamed.clone(), alice_personal.clone()];
        assert_eq!(
            workspace_display_name(&own_renamed, &renamed_list),
            "マイノート"
        );
        assert_eq!(
            workspace_display_name(&alice_personal, &renamed_list),
            "個人用 (Alice)"
        );

        // Two shared workspaces with the same name and unknown owner still get
        // distinct labels via their short id.
        let other_unknown = ws(5, "個人用", false);
        let double_unknown = vec![
            own_personal.clone(),
            unknown_personal.clone(),
            other_unknown.clone(),
        ];
        assert_ne!(
            workspace_display_name(&unknown_personal, &double_unknown),
            workspace_display_name(&other_unknown, &double_unknown)
        );
    }
}
