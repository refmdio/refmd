//! A verified authorization log with the state after each entry, which
//! content changes refer to (authorization, section 7).

use super::entry::AuthorizationEntry;
use super::state::{Accounts, EntryError, WorkspaceState};
use crate::wire::{AuthorizationRef, Hash};

/// The states of a workspace after each verified entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizationLog {
    pub(crate) states: Vec<WorkspaceState>,
}

impl AuthorizationLog {
    /// Verifies the creation entry.
    pub fn create(
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<Self, EntryError> {
        Ok(Self {
            states: vec![WorkspaceState::create(entry, accounts)?],
        })
    }

    /// Verifies a whole log from its creation entry.
    pub fn verify<'a>(
        entries: impl IntoIterator<Item = &'a AuthorizationEntry>,
        accounts: &impl Accounts,
    ) -> Result<Self, EntryError> {
        let mut entries = entries.into_iter();
        let mut log = Self::create(entries.next().ok_or(EntryError::InvalidCreation)?, accounts)?;
        for entry in entries {
            log.apply(entry, accounts)?;
        }
        Ok(log)
    }

    /// Verifies and appends the next entry. The log is unchanged if the entry
    /// is rejected.
    pub fn apply(
        &mut self,
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<(), EntryError> {
        let next = self.current().apply(entry, accounts)?;
        self.states.push(next);
        Ok(())
    }

    /// The number of verified entries.
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// Whether the log has no entries, which a verified log never is.
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Drops the entries after the first `len`, to undo entries applied
    /// tentatively. The creation entry is always kept.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.states.truncate(len.max(1));
    }

    /// The state after the latest entry.
    pub fn current(&self) -> &WorkspaceState {
        self.states
            .last()
            .expect("a verified log has a creation entry")
    }

    /// A reference to the latest state, which content changes record.
    pub fn current_ref(&self) -> AuthorizationRef {
        AuthorizationRef {
            sequence: self.current().sequence(),
            entry: self.current().last_hash(),
        }
    }

    /// The state that `reference` names, if it is consistent with this log.
    pub fn state(&self, reference: &AuthorizationRef) -> Result<&WorkspaceState, StateError> {
        let state = self
            .states
            .get(reference.sequence as usize)
            .ok_or(StateError::Unknown)?;
        if state.last_hash() == reference.entry {
            Ok(state)
        } else {
            Err(StateError::Conflict(reference.entry, state.last_hash()))
        }
    }
}

/// A content change refers to a state this log does not confirm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateError {
    /// The referenced entry is beyond the verified log.
    Unknown,
    /// The referenced entry differs from the verified entry at that sequence
    /// number: the referenced hash and the verified one.
    Conflict(Hash, Hash),
}
