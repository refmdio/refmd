//! What the MCP server may see and change (docs/mcp.md, section 4).
//!
//! Every tool and resource passes through [`Access::check`], the one place
//! where the server's scope is enforced. The scope is the workspaces given
//! with `--workspace` and whether changes are allowed; a restricted device's
//! certificate scope maps onto the same check.

use std::collections::BTreeSet;

use refmd_engine::session::auth::encode_id;
use refmd_engine::{Engine, Id, WorkspaceSummary};

use crate::error::CliError;

/// What a tool does to a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Lists, searches, or reads.
    Read,
    /// Creates documents and folders, changes their text, moves, or renames
    /// them: the `edit` permission.
    Edit,
    /// Moves to the trash: the `delete` permission.
    Delete,
}

/// The scope of the MCP server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// The visible workspaces; `None` for every workspace of the account.
    workspaces: Option<BTreeSet<Id>>,
    read_only: bool,
}

impl Access {
    pub fn new(workspaces: Option<BTreeSet<Id>>, read_only: bool) -> Self {
        Self {
            workspaces,
            read_only,
        }
    }

    /// Whether tools that change workspaces are offered.
    pub fn allows_changes(&self) -> bool {
        !self.read_only
    }

    /// Whether a workspace is visible.
    pub fn sees(&self, workspace: Id) -> bool {
        self.workspaces
            .as_ref()
            .is_none_or(|workspaces| workspaces.contains(&workspace))
    }

    /// Checks that `action` is allowed in `workspace`. A workspace outside
    /// the scope is reported as not existing.
    pub fn check(&self, workspace: Id, action: Action) -> Result<(), CliError> {
        if !self.sees(workspace) {
            return Err(CliError::not_found(format!(
                "no workspace @{}",
                encode_id(&workspace)
            )));
        }
        if action != Action::Read && self.read_only {
            return Err(CliError::usage("this server only reads documents"));
        }
        Ok(())
    }

    /// The account's workspaces within the scope.
    pub fn workspaces(&self, engine: &Engine) -> Result<Vec<WorkspaceSummary>, CliError> {
        Ok(engine
            .workspaces()?
            .into_iter()
            .filter(|summary| !summary.pending && self.sees(summary.workspace))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_workspaces_and_changes_in_one_place() {
        let (seen, hidden) = (Id([1; 16]), Id([2; 16]));
        let access = Access::new(Some(BTreeSet::from([seen])), false);
        assert!(access.check(seen, Action::Edit).is_ok());
        assert!(access.check(hidden, Action::Read).is_err());
        let read_only = Access::new(None, true);
        assert!(read_only.check(hidden, Action::Read).is_ok());
        assert!(read_only.check(hidden, Action::Delete).is_err());
        assert!(!read_only.allows_changes());
    }
}
