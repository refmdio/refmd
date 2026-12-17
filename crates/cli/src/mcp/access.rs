//! What the MCP server may see and change (docs/mcp.md, section 5).
//!
//! Every tool and resource passes through [`Access::check`], the one place
//! where the server's scope is enforced. The scope combines the options
//! `--workspace` and `--read-only`, the scope of a restricted device's
//! certificate, and the account's permissions in each workspace.

use std::collections::{BTreeMap, BTreeSet};

use refmd_engine::session::auth::encode_id;
use refmd_engine::{Engine, Id, WorkspaceSummary};
use refmd_protocol::account::ScopeEntry;
use refmd_protocol::authorization::{Permission, Permissions, ShareLevel};

use crate::error::CliError;

/// What a tool does to a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Lists, searches, or reads.
    Read,
    /// Posts or resolves comments: the `comment` permission.
    Comment,
    /// Creates documents and folders, changes their text, moves, or renames
    /// them: the `edit` permission.
    Edit,
    /// Moves to the trash: the `delete` permission.
    Delete,
}

impl Action {
    fn permission(self) -> Option<Permission> {
        match self {
            Self::Read => None,
            Self::Comment => Some(Permission::Comment),
            Self::Edit => Some(Permission::Edit),
            Self::Delete => Some(Permission::Delete),
        }
    }
}

/// What a restricted device's certificate grants in one workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Grant {
    /// Permissions in the whole workspace.
    workspace: Option<Permissions>,
    /// Permissions in single resources.
    resources: BTreeMap<Id, Permissions>,
}

/// The scope of the MCP server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// The workspaces given with `--workspace`; `None` for every workspace.
    workspaces: Option<BTreeSet<Id>>,
    read_only: bool,
    /// The scope of a restricted device; `None` for a full device.
    device: Option<BTreeMap<Id, Grant>>,
    /// Whether changes may put content where a share link exposes it.
    allow_shared: bool,
}

impl Access {
    pub fn new(workspaces: Option<BTreeSet<Id>>, read_only: bool) -> Self {
        Self {
            workspaces,
            read_only,
            device: None,
            allow_shared: false,
        }
    }

    /// Allows changes where a share link exposes them (`--allow-shared`).
    pub fn allowing_shared(mut self, allow: bool) -> Self {
        self.allow_shared = allow;
        self
    }

    /// Checks a change that puts content at `place`, which share links at
    /// `level` cover, if any. Anyone holding such a link reads what is put
    /// there, so these changes need `--allow-shared`: text that a model was
    /// tricked into copying there would otherwise leave the account.
    pub fn check_shared(&self, level: Option<ShareLevel>, place: &str) -> Result<(), CliError> {
        match level {
            Some(level) if !self.allow_shared => Err(CliError::failure(format!(
                "{place} is shared by a link that lets anyone holding it {}; this server does not \
                 change shared documents or put content into shared folders unless it runs with \
                 --allow-shared. Ask the user to make this change.",
                match level {
                    ShareLevel::View => "read it",
                    ShareLevel::Comment => "read and comment on it",
                    ShareLevel::Edit => "read and edit it",
                }
            ))),
            _ => Ok(()),
        }
    }

    /// Limits the scope to what a restricted device's certificate grants.
    pub fn with_device_scope(mut self, scope: &[ScopeEntry]) -> Self {
        let mut grants: BTreeMap<Id, Grant> = BTreeMap::new();
        for entry in scope {
            let grant = grants.entry(entry.workspace).or_default();
            match entry.resource {
                None => {
                    let previous = grant.workspace.unwrap_or(Permissions::NONE);
                    grant.workspace = Some(previous.union(entry.permissions));
                }
                Some(resource) => {
                    let previous = grant
                        .resources
                        .get(&resource)
                        .copied()
                        .unwrap_or(Permissions::NONE);
                    grant
                        .resources
                        .insert(resource, previous.union(entry.permissions));
                }
            }
        }
        self.device = Some(grants);
        self
    }

    /// The scope for this device: a restricted device's certificate limits
    /// it further.
    pub fn for_device(engine: &Engine, workspaces: Option<BTreeSet<Id>>, read_only: bool) -> Self {
        let access = Self::new(workspaces, read_only);
        match engine.device_scope() {
            Some(scope) => access.with_device_scope(&scope),
            None => access,
        }
    }

    /// Whether the server runs as a restricted device.
    pub fn is_restricted(&self) -> bool {
        self.device.is_some()
    }

    /// Whether a workspace is visible.
    pub fn sees(&self, workspace: Id) -> bool {
        self.workspaces
            .as_ref()
            .is_none_or(|workspaces| workspaces.contains(&workspace))
            && self
                .device
                .as_ref()
                .is_none_or(|grants| grants.contains_key(&workspace))
    }

    /// Whether a document or folder is visible: a restricted device whose
    /// certificate names single resources of a workspace sees only those.
    pub fn sees_item(&self, workspace: Id, resource: Id) -> bool {
        self.sees(workspace)
            && self.device.as_ref().is_none_or(|grants| {
                grants.get(&workspace).is_some_and(|grant| {
                    grant.workspace.is_some() || grant.resources.contains_key(&resource)
                })
            })
    }

    /// Whether tools for `action` may succeed in some workspace, so that the
    /// server offers them.
    pub fn offers(&self, action: Action) -> bool {
        let Some(permission) = action.permission() else {
            return true;
        };
        !self.read_only
            && self.device.as_ref().is_none_or(|grants| {
                grants.iter().any(|(workspace, grant)| {
                    self.sees(*workspace)
                        && (grant
                            .workspace
                            .is_some_and(|granted| granted.contains(permission))
                            || grant
                                .resources
                                .values()
                                .any(|granted| granted.contains(permission)))
                })
            })
    }

    /// Checks that `action` is allowed in `workspace`, or on one of its
    /// resources. A workspace or resource outside the scope is reported as
    /// not existing.
    pub fn check(
        &self,
        engine: &Engine,
        workspace: Id,
        resource: Option<Id>,
        action: Action,
    ) -> Result<(), CliError> {
        let hidden = || CliError::not_found(format!("no workspace @{}", encode_id(&workspace)));
        if !self.sees(workspace)
            || resource.is_some_and(|resource| !self.sees_item(workspace, resource))
        {
            return Err(hidden());
        }
        let member = engine
            .account()?
            .and_then(|account| {
                engine
                    .workspace(&workspace)?
                    .current_state()
                    .effective_permissions(&account, &refmd_protocol::account::DeviceKind::Full)
            })
            .unwrap_or(Permissions::NONE);
        if !member.contains(Permission::Automation) {
            return Err(hidden());
        }
        let Some(permission) = action.permission() else {
            return Ok(());
        };
        if self.read_only {
            return Err(CliError::usage("this server only reads documents"));
        }
        let granted = match &self.device {
            None => Permissions::ALL,
            Some(grants) => {
                let grant = grants.get(&workspace).ok_or_else(hidden)?;
                let in_resource = resource.and_then(|resource| grant.resources.get(&resource));
                grant
                    .workspace
                    .unwrap_or(Permissions::NONE)
                    .union(in_resource.copied().unwrap_or(Permissions::NONE))
            }
        };
        if !granted.contains(permission) {
            return Err(CliError::failure(format!(
                "this device's access does not include the `{}` permission here",
                permission.name()
            )));
        }
        if !member.contains(permission) {
            return Err(CliError::failure(format!(
                "this account's role in the workspace does not include the `{}` permission",
                permission.name()
            )));
        }
        Ok(())
    }

    /// The account's workspaces within the scope whose role permits automation.
    pub fn workspaces(&self, engine: &Engine) -> Result<Vec<WorkspaceSummary>, CliError> {
        let account = engine.account()?;
        Ok(engine
            .workspaces()?
            .into_iter()
            .filter(|summary| {
                !summary.pending
                    && self.sees(summary.workspace)
                    && account
                        .and_then(|acct| {
                            engine
                                .workspace(&summary.workspace)?
                                .current_state()
                                .effective_permissions(
                                    &acct,
                                    &refmd_protocol::account::DeviceKind::Full,
                                )
                        })
                        .is_some_and(|perms| perms.contains(Permission::Automation))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_options_and_a_device_scope() {
        let (notes, private, other) = (Id([1; 16]), Id([2; 16]), Id([3; 16]));
        let options = Access::new(Some(BTreeSet::from([notes, private])), false);
        assert!(options.sees(notes) && !options.sees(other));
        assert!(options.offers(Action::Delete));
        let read_only = Access::new(None, true);
        assert!(read_only.offers(Action::Read) && !read_only.offers(Action::Edit));

        let readable = Permissions::of(&[Permission::Comment]);
        let writable = Permissions::of(&[Permission::Comment, Permission::Edit]);
        let plan = Id([9; 16]);
        let device = options.clone().with_device_scope(&[
            ScopeEntry {
                workspace: notes,
                resource: None,
                permissions: readable,
            },
            ScopeEntry {
                workspace: other,
                resource: Some(plan),
                permissions: writable,
            },
        ]);
        assert!(device.is_restricted());
        assert!(device.sees(notes) && !device.sees(private) && !device.sees(other));
        assert!(
            !device.offers(Action::Edit),
            "editing is granted only outside --workspace"
        );
        let unfiltered = Access::new(None, false).with_device_scope(&[ScopeEntry {
            workspace: other,
            resource: Some(plan),
            permissions: writable,
        }]);
        assert!(unfiltered.sees_item(other, plan));
        assert!(!unfiltered.sees_item(other, Id([8; 16])));
        assert!(unfiltered.offers(Action::Edit) && !unfiltered.offers(Action::Delete));
    }
}
