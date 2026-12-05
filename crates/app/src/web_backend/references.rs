//! Tags and backlinks in the web client, from its engine worker.

use refmd_web_api::{Call, Reply as Answer};

use super::{Transport, WebBackend, document_items};
use crate::shared::tags::References;
use crate::shared::{DocumentItem, ItemId, Reply};

impl<T: Transport> References for WebBackend<T> {
    fn document_tags(&self, workspace: ItemId, resource: ItemId) -> Reply<Vec<String>> {
        let call = Call::DocumentTags {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Tags { tags } => Some(tags),
            _ => None,
        })
    }

    fn set_document_tags(
        &self,
        workspace: ItemId,
        resource: ItemId,
        tags: Vec<String>,
    ) -> Reply<()> {
        self.done(Call::SetDocumentTags {
            workspace: workspace.encode(),
            resource: resource.encode(),
            tags,
        })
    }

    fn workspace_tags(&self, workspace: ItemId) -> Reply<Vec<String>> {
        let call = Call::WorkspaceTags {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Tags { tags } => Some(tags),
            _ => None,
        })
    }

    fn backlinks(&self, workspace: ItemId, resource: ItemId) -> Reply<Vec<DocumentItem>> {
        let call = Call::Backlinks {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Documents { documents } => Some(document_items(documents)),
            _ => None,
        })
    }
}
