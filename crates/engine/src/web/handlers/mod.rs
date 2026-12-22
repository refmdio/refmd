//! The engine worker's answers about the document tree and the trash,
//! members and invitations, devices, and share links. Each mirrors an engine
//! operation; changes wake the session so that it sends them.

use refmd_protocol::authorization::Permission;

use super::http::{self, WebTransport, map_web_ui_error};
use super::messages::{
    self, Call, Device, Document, Enrolling, EnrollmentPrompt, Invitation, Invited, Link, Member,
    MemberComment, MemberThread, Reply, Role, ShareLevel, Version, decode_id, encode_id,
};
use super::session::{self, now, verified_account};
use super::worker::{TabChanges, changed, shared_engine, with_engine};
use crate::api_client::{self, FederatedInviteOutcome, WorkflowError};
use crate::{AcceptedInvitation, Error, Id, Intent};

fn map_web_workflow_error(error: WorkflowError<http::TokenError>) -> String {
    match error {
        WorkflowError::Api(err) => map_web_ui_error(err),
        WorkflowError::Engine(err) => err.to_string(),
        WorkflowError::Invalid(msg) => msg.to_owned(),
    }
}

fn id(text: &str) -> Result<Id, String> {
    decode_id(text).ok_or_else(|| "invalid identifier".to_owned())
}

/// Runs a change and wakes the session to send it.
fn change(body: impl FnOnce(&mut crate::Engine) -> Result<(), Error>) -> Result<Reply, String> {
    with_engine(body)?;
    changed();
    Ok(Reply::Done)
}

pub(super) fn enrolling(progress: crate::Enrolling) -> Enrolling {
    match progress {
        crate::Enrolling::NotRequested => Enrolling::NotRequested,
        crate::Enrolling::Waiting => Enrolling::Waiting,
        crate::Enrolling::Compare { emoji } => Enrolling::Compare {
            emoji: emoji.to_vec(),
        },
        crate::Enrolling::Declined => Enrolling::Declined,
        crate::Enrolling::Expired => Enrolling::Expired,
        crate::Enrolling::Enrolled => Enrolling::Enrolled,
    }
}

pub(super) fn prompts(prompts: Vec<crate::EnrollmentPrompt>) -> Vec<EnrollmentPrompt> {
    prompts
        .into_iter()
        .map(|prompt| EnrollmentPrompt {
            request: encode_hash(&prompt.request),
            device: encode_id(&prompt.device),
            description: prompt.description,
            stored: prompt.stored,
            emoji: prompt.emoji.to_vec(),
        })
        .collect()
}

fn encode_hash(hash: &refmd_protocol::wire::Hash) -> String {
    use base64ct::{Base64UrlUnpadded, Encoding};
    Base64UrlUnpadded::encode_string(&hash.0)
}

fn decode_hash(text: &str) -> Result<refmd_protocol::wire::Hash, String> {
    use base64ct::{Base64UrlUnpadded, Encoding};
    Base64UrlUnpadded::decode_vec(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .map(refmd_protocol::wire::Hash)
        .ok_or_else(|| "invalid request".to_owned())
}

/// The scope of a device with limited access to these workspaces: to
/// comment and, if `edit`, to change documents.
fn limited_scope(
    workspaces: &[String],
    edit: bool,
) -> Result<Vec<refmd_protocol::account::ScopeEntry>, String> {
    let mut permissions = vec![Permission::Comment];
    if edit {
        permissions.push(Permission::Edit);
    }
    let permissions = refmd_protocol::authorization::Permissions::of(&permissions);
    workspaces
        .iter()
        .map(|workspace| {
            Ok(refmd_protocol::account::ScopeEntry {
                workspace: id(workspace)?,
                resource: None,
                permissions,
            })
        })
        .collect()
}

fn level(level: ShareLevel) -> crate::ShareLevel {
    match level {
        ShareLevel::View => crate::ShareLevel::View,
        ShareLevel::Comment => crate::ShareLevel::Comment,
        ShareLevel::Edit => crate::ShareLevel::Edit,
    }
}

fn level_of(level: crate::ShareLevel) -> ShareLevel {
    match level {
        crate::ShareLevel::View => ShareLevel::View,
        crate::ShareLevel::Comment => ShareLevel::Comment,
        crate::ShareLevel::Edit => ShareLevel::Edit,
    }
}

/// An added invitation for display, with the safety number the user may
/// compare with the added person.
pub(super) fn invitation(engine: &crate::Engine, invitation: &AcceptedInvitation) -> Invitation {
    Invitation {
        email: invitation.email.clone(),
        account: encode_id(&invitation.account),
        workspace: encode_id(&invitation.workspace),
        safety_number: engine.safety_number(invitation.account),
    }
}

/// The server's origin, such as `https://refmd.example`, which share link
/// URLs name.
fn host() -> Result<String, String> {
    http::origin()
}

fn documents(list: Vec<crate::DocumentSummary>) -> Reply {
    Reply::Documents {
        documents: list
            .into_iter()
            .map(|document| Document {
                id: encode_id(&document.resource),
                title: document.title,
                kind: document.kind,
                parent: document.parent.as_ref().map(encode_id),
                trashed: document.trashed,
            })
            .collect(),
    }
}

/// Answers a request about the tree, members, devices, or share links.
mod account;
mod collab;
mod members;
mod plugins;
mod publish;
mod tree;

/// Answers a request about the tree, members, devices, or share links.
pub(super) async fn answer(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::MoveDocument { .. }
        | Call::TrashDocument { .. }
        | Call::RestoreDocument { .. }
        | Call::PurgeDocument { .. }
        | Call::EmptyTrash { .. }
        | Call::ImportFiles { .. }
        | Call::ExportTree { .. }
        | Call::DocumentTags { .. }
        | Call::SetDocumentTags { .. }
        | Call::WorkspaceTags { .. }
        | Call::Backlinks { .. }
        | Call::AuditLog { .. }
        | Call::Forks
        | Call::DismissFork { .. }
        | Call::FederationWarnings
        | Call::DismissFederationWarning { .. }
        | Call::TrashedDocuments { .. }
        | Call::CanPurge { .. } => tree::handle(call, tab_changes).await,

        Call::Members { .. }
        | Call::Invite { .. }
        | Call::ChangeMemberRole { .. }
        | Call::RemoveMember { .. }
        | Call::DeleteWorkspace { .. }
        | Call::PromoteToOwner { .. }
        | Call::TransferOwnership { .. }
        | Call::DefineRole { .. }
        | Call::ChangeRole { .. }
        | Call::DeleteRole { .. }
        | Call::WaitingInvitations
        | Call::PendingInvitations { .. }
        | Call::CancelInvitation { .. }
        | Call::SetIdentityVerified { .. } => members::handle(call, tab_changes).await,

        Call::RestoreWithRecoveryKey { .. }
        | Call::Devices
        | Call::RequestEnrollment
        | Call::ApproveEnrollment { .. }
        | Call::DenyEnrollment { .. }
        | Call::ChangeDeviceWorkspaces { .. }
        | Call::RemoveDevice { .. }
        | Call::SignOutEverywhere
        | Call::AuthMethods
        | Call::SetPassword { .. }
        | Call::RequestPasswordResetCode
        | Call::RemovePassword
        | Call::RenamePasskey { .. }
        | Call::DeletePasskey { .. }
        | Call::UnlinkProvider { .. }
        | Call::RequestEmailChange { .. }
        | Call::ConfirmEmailChange { .. }
        | Call::AccountUsage
        | Call::Sessions
        | Call::RevokeSession { .. }
        | Call::ReceivedInvitations
        | Call::DeclineInvitation { .. }
        | Call::AccountHandle
        | Call::ClaimHandle { .. }
        | Call::FederatedInvites
        | Call::AcceptFederatedInvite { .. }
        | Call::DeclineFederatedInvite { .. }
        | Call::ResendInvitation { .. }
        | Call::WorkspacePublications { .. }
        | Call::Notifications
        | Call::MarkNotificationsRead { .. }
        | Call::WorkspaceAttachments { .. }
        | Call::DeleteAttachment { .. }
        | Call::GcAttachmentCache { .. }
        | Call::WorkspaceGraph { .. }
        | Call::AccountDeletionPreview
        | Call::SendDeleteAccountCode
        | Call::DeleteAccount { .. }
        | Call::SkippedObjects
        | Call::MemberDisplayName
        | Call::SetMemberDisplayName { .. } => account::handle(call, tab_changes).await,

        Call::DocumentComments { .. }
        | Call::PostComment { .. }
        | Call::EditComment { .. }
        | Call::DeleteComment { .. }
        | Call::ResolveThread { .. }
        | Call::Versions { .. }
        | Call::VersionText { .. }
        | Call::RestoreVersion { .. }
        | Call::Attach { .. }
        | Call::DocumentAttachments { .. }
        | Call::Attachment { .. }
        | Call::AttachmentStatus { .. } => collab::handle(call, tab_changes).await,

        Call::PluginState
        | Call::SetPluginSetting { .. }
        | Call::DeletePluginSecrets { .. }
        | Call::WorkspacePlugins { .. }
        | Call::SetWorkspacePlugins { .. }
        | Call::PluginHost { .. } => plugins::handle(call, tab_changes).await,

        Call::WorkspaceSettings { .. }
        | Call::SaveWorkspaceSettings { .. }
        | Call::Retention
        | Call::CanPublish { .. }
        | Call::PublicationDraft { .. }
        | Call::Publish { .. }
        | Call::PublicationStatus { .. }
        | Call::WithdrawPublication { .. }
        | Call::ShareLinks { .. }
        | Call::CreateShareLink { .. }
        | Call::ShareLinkUrl { .. }
        | Call::RevokeShareLink { .. }
        | Call::ChangeShareLink { .. } => publish::handle(call, tab_changes).await,

        other => Err(format!("unsupported request: {other:?}")),
    }
}

/// A fork as the page shows it.
fn web_fork(fork: &crate::Fork, own: Option<Id>) -> refmd_web_api::Fork {
    use crate::ForkEvidence as Evidence;
    use refmd_web_api::ForkEvidence as Web;
    let scope = match fork.scope {
        crate::Scope::Workspace(workspace) => refmd_web_api::ForkScope::Workspace {
            id: refmd_web_api::encode_id(&workspace.0),
        },
        crate::Scope::Account(account) => refmd_web_api::ForkScope::Account {
            id: refmd_web_api::encode_id(&account.0),
            own: Some(account) == own,
        },
    };
    let (evidence, sequence) = match fork.evidence {
        Evidence::SecondEntry { sequence } => (Web::SecondEntry, sequence),
        Evidence::OtherHistory { sequence } => (Web::OtherHistory, sequence),
        Evidence::ConflictingObject => (Web::ConflictingObject, 0),
        Evidence::SecondRecord { sequence } => (Web::SecondRecord, sequence),
    };
    refmd_web_api::Fork {
        scope,
        evidence,
        sequence,
    }
}

/// The engine's version a message names.
fn engine_version(version: &Version) -> Result<crate::DocumentVersion, String> {
    Ok(crate::DocumentVersion {
        peer: version.peer,
        counter: version.counter,
        at: version.at,
        author: version.author.as_deref().map(id).transpose()?,
        mine: version.mine,
        own_account: version.own_account,
    })
}
