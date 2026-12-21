use serde_json::{Value, json};

use crate::error::CliError;
use crate::path::{self, Path};
use crate::remote::Remote;

use super::{Report, decode_cli_id, id_text, now};

/// `workspace list`.
pub fn workspace_list(remote: &dyn Remote) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let workspaces = engine.workspaces()?;
    let text = workspaces
        .iter()
        .map(|summary| {
            let name = summary.name.as_deref().unwrap_or("(name not available)");
            let pending = if summary.pending {
                "  (not yet stored by the server)"
            } else {
                ""
            };
            format!(
                "{}\t@{}{pending}",
                path::escape(name),
                id_text(&summary.workspace)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let json = Value::Array(
        workspaces
            .iter()
            .map(|summary| {
                json!({
                    "id": id_text(&summary.workspace),
                    "name": summary.name,
                    "pending": summary.pending,
                })
            })
            .collect(),
    );
    Ok(Report::new(text, json))
}

/// `workspace create NAME`.
pub fn workspace_create(remote: &dyn Remote, name: &str) -> Result<Report, CliError> {
    if name.trim().is_empty() {
        return Err(CliError::usage("give the workspace a name"));
    }
    let workspace = remote.lock()?.create_workspace(name, now())?;
    Ok(Report::new(
        format!(
            "Created workspace {} (@{})",
            path::escape(name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "name": name }),
    ))
}

/// `workspace delete WORKSPACE`.
pub fn workspace_delete(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let name = engine.workspace_name(workspace).unwrap_or_default();
    engine.delete_workspace(workspace, now())?;
    Ok(Report::new(
        format!(
            "Deleted workspace {} (@{})",
            path::escape(&name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "deleted": true }),
    ))
}

/// `workspace leave WORKSPACE`.
pub fn workspace_leave(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let own = engine
        .account()?
        .ok_or_else(|| CliError::signed_out("not signed in"))?;
    if engine.is_last_owner(workspace) {
        return Err(CliError::usage(
            "you are the only owner; transfer ownership or delete the workspace instead",
        ));
    }
    let name = engine.workspace_name(workspace).unwrap_or_default();
    engine.change_members(
        workspace,
        refmd_engine::Intent::RemoveMember { account: own },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Left workspace {} (@{})",
            path::escape(&name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "left": true }),
    ))
}

/// `workspace members WORKSPACE`.
pub fn workspace_members(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let members = engine.members(workspace)?;
    let text = members
        .iter()
        .map(|m| {
            let name = engine
                .member_display_name(m.account)
                .or_else(|| engine.member_email(m.account))
                .unwrap_or_else(|| "-".to_owned());
            let you = if m.you { " (you)" } else { "" };
            format!("{}\t@{}\t{}{you}", name, id_text(&m.account), m.role_name)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let json = Value::Array(
        members
            .iter()
            .map(|m| {
                json!({
                    "account": id_text(&m.account),
                    "role": m.role_name,
                    "owner": m.owner,
                    "you": m.you,
                    "name": engine.member_display_name(m.account),
                    "email": engine.member_email(m.account),
                })
            })
            .collect(),
    );
    Ok(Report::new(text, json))
}

/// `workspace promote-owner WORKSPACE ACCOUNT`.
pub fn workspace_promote_owner(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    engine.promote_to_owner(workspace, account, now())?;
    Ok(Report::new(
        format!(
            "Promoted @{} to Owner in @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "role": "Owner" }),
    ))
}

/// `workspace remove-member WORKSPACE ACCOUNT`.
pub fn workspace_remove_member(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    engine.change_members(
        workspace,
        refmd_engine::Intent::RemoveMember { account },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Removed @{} from @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "removed": true }),
    ))
}

/// `workspace set-role WORKSPACE ACCOUNT ROLE`.
pub fn workspace_set_role(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
    role_name: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let roles = engine.roles(workspace)?;
    let (role_id, resolved_name, _) = roles
        .into_iter()
        .find(|(_, name, _)| name.eq_ignore_ascii_case(role_name))
        .ok_or_else(|| CliError::not_found(format!("no role named {role_name:?}")))?;
    engine.change_members(
        workspace,
        refmd_engine::Intent::ChangeMemberRole {
            account,
            role: role_id,
        },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Set @{} role to {resolved_name} in @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "role": resolved_name }),
    ))
}

/// `workspace transfer-owner WORKSPACE ACCOUNT [--demote-role ROLE]`.
pub fn workspace_transfer_owner(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
    demote_role: Option<&str>,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let roles = engine.roles(workspace)?;
    let target_name = demote_role.unwrap_or("Admin");
    let (demote_id, demote_name) = roles
        .iter()
        .find(|(_, name, _)| name.eq_ignore_ascii_case(target_name))
        .or_else(|| {
            if demote_role.is_none() {
                roles.iter().max_by_key(|(_, _, p)| p.bits().count_ones())
            } else {
                None
            }
        })
        .map(|(id, name, _)| (*id, name.clone()))
        .ok_or_else(|| CliError::not_found(format!("no role named {target_name}")))?;
    engine.transfer_ownership(workspace, account, demote_id, now())?;
    Ok(Report::new(
        format!(
            "Transferred ownership of @{} to @{} (your role is now {})",
            id_text(&workspace),
            id_text(&account),
            demote_name
        ),
        json!({
            "workspace": id_text(&workspace),
            "new_owner": id_text(&account),
            "demoted_to": demote_name,
        }),
    ))
}
