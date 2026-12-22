//! Document tree, tags, backlinks, audit, forks, warnings, and trash handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::MoveDocument {
            workspace,
            resource,
            parent,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let parent = parent.as_deref().map(id).transpose()?;
            let reply = change(|engine| engine.move_document(workspace, resource, parent, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::TrashDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.trash_document(workspace, resource, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::RestoreDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.restore_document(workspace, resource, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::PurgeDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.purge_document(workspace, resource))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::EmptyTrash { workspace } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let reply = change(|engine| engine.empty_trash(workspace).map(|_| ()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::ImportFiles {
            workspace,
            parent,
            files,
        } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let parent = parent.as_deref().map(id).transpose()?;
            let is_single_zip = files.len() == 1
                && files[0]
                    .path
                    .last()
                    .is_some_and(|name| crate::transfer::is_zip(name));
            let summary = if is_single_zip {
                let bytes = files[0]
                    .bytes()
                    .ok_or_else(|| "invalid ZIP data".to_owned())?;
                let mut zip = crate::transfer::zip::ZipSource::from_bytes(bytes)?;
                with_engine(|engine| engine.import_tree(workspace, parent, &mut zip, false, now()))?
            } else {
                let mut tree = crate::transfer::MemoryTree {
                    files: files
                        .into_iter()
                        .filter_map(|file| {
                            Some(crate::transfer::TreeFile {
                                bytes: file.bytes()?,
                                path: file.path,
                            })
                        })
                        .collect(),
                };
                with_engine(|engine| {
                    engine.import_tree(workspace, parent, &mut tree, false, now())
                })?
            };
            changed();
            tab_changes.workspace(ws_key);
            Ok(Reply::Imported {
                documents: summary.documents.len() as u32,
                folders: summary.folders as u32,
                attachments: summary.attachments as u32,
                skipped: summary.skipped,
            })
        }
        Call::ExportTree { workspace, root } => {
            let workspace = id(&workspace)?;
            let root = root.as_deref().map(id).transpose()?;
            let export = with_engine(|engine| engine.export_tree(workspace, root))?;
            Ok(Reply::Exported {
                files: export
                    .files
                    .into_iter()
                    .map(|file| refmd_web_api::TransferFile::new(file.path, &file.bytes))
                    .collect(),
                skipped: export.skipped.len() as u32,
                missing_attachments: export.missing_attachments as u32,
            })
        }
        Call::DocumentTags {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| engine.document_tags(workspace, resource))
                .map(|tags| Reply::Tags { tags })
        }
        Call::SetDocumentTags {
            workspace,
            resource,
            tags,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply =
                change(|engine| engine.set_document_tags(workspace, resource, &tags, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::WorkspaceTags { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.workspace_tags(workspace)).map(|tags| Reply::Tags {
                tags: tags.into_iter().map(|(tag, _)| tag).collect(),
            })
        }
        Call::Backlinks {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| engine.backlinks(workspace, resource)).map(documents)
        }
        Call::AuditLog { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.audit_rows(workspace)).map(|log| Reply::AuditLog { log })
        }
        Call::Forks => with_engine(|engine| {
            let own = engine.account()?;
            Ok(engine
                .forks()?
                .iter()
                .map(|fork| web_fork(fork, own))
                .collect())
        })
        .map(|forks| Reply::Forks { forks }),
        Call::DismissFork { scope } => {
            let ws_key = match &scope {
                refmd_web_api::ForkScope::Workspace { id } => Some(id.clone()),
                refmd_web_api::ForkScope::Account { .. } => None,
            };
            let scope = match scope {
                refmd_web_api::ForkScope::Workspace { id: workspace } => {
                    crate::Scope::Workspace(id(&workspace)?)
                }
                refmd_web_api::ForkScope::Account { id: account, .. } => {
                    crate::Scope::Account(id(&account)?)
                }
            };
            let reply = change(|engine| engine.dismiss_fork(scope))?;
            if let Some(ws_key) = ws_key {
                tab_changes.workspace(ws_key);
            }
            tab_changes.account();
            Ok(reply)
        }
        Call::FederationWarnings => with_engine(|engine| {
            Ok(engine
                .all_eclipse_warnings()?
                .into_iter()
                .map(|w| refmd_web_api::FederationWarning {
                    workspace: encode_id(&w.workspace),
                    warning_kind: w.warning_kind,
                    detail: w.detail,
                    recorded_at: w.recorded_at,
                })
                .collect())
        })
        .map(|warnings| Reply::FederationWarnings { warnings }),
        Call::DismissFederationWarning {
            workspace,
            warning_kind,
        } => {
            let ws_key = workspace.clone();
            let ws_id = id(&workspace)?;
            let reply = change(|engine| engine.clear_eclipse_warning(ws_id, &warning_kind))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::TrashedDocuments { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.trashed_documents(workspace)).map(documents)
        }
        Call::CanPurge { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let allowed = engine
                    .permissions(workspace)
                    .is_some_and(|p| p.contains(Permission::Purge));
                Ok(Reply::Allowed { allowed })
            })
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}
