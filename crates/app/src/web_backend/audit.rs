//! The audit log in the web client, from its engine worker.

use refmd_web_api::{Call, Reply as Answer};

use super::{Transport, WebBackend};
use crate::shared::audit::{Audit, AuditLog};
use crate::shared::{ItemId, Reply};

impl<T: Transport> Audit for WebBackend<T> {
    fn audit_log(&self, workspace: ItemId) -> Reply<AuditLog> {
        let call = Call::AuditLog {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::AuditLog { log } => Some(log),
            _ => None,
        })
    }
}
